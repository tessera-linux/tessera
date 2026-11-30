//! Classification of the indirect commands the clamp batches: one `tessera-clamp:` line per period (the same
//! period as `tessera-cost:` and `tessera-drops:`, `TESSERA_LIVE_COST_EVERY`), to size option (b) of
//! `docs/research/43-clamp-cost.md` before it is built: one clamp batch at the start of a submission for every
//! command whose argument range and count word (when counted) lie outside the submission's written sets.
//! Nothing moves; this only counts.
//!
//! The written sets are `indirect::WrittenSet` (ranges the GPU may write in this submission; reset per
//! submission in `submit.rs`) and `objects.uav_buffers` (buffer resources created with unordered-access flags;
//! kept for the whole run). `hoist` (`lists.rs`) runs at the start of every decode batch and right after every
//! writer, and its batch covers the commands up to the next writer, so when it classifies, the sets hold every
//! write that can precede the batched commands' reads: a class `outside` command's ranges are written by
//! nothing ahead of it in the submission, so far as the sets know.
//!
//! Per batched command:
//!
//! - `outside`: argument range and count word (when counted) both outside both written sets — the command could
//!   be clamped once at the start of the submission;
//! - `overlap`: the argument range or the count word shares a byte with a written set — the command needs the
//!   clamp where it is;
//! - `count_unchecked`: the command has a count word. Today's writability test (`gpu_args`, `lists.rs`) checks
//!   the argument range only, so the count word's overlap is unknown to the code that runs today; these count
//!   how often that gap matters.
//!
//! The line also counts the clamp batches of the period and, of those, the batches that would remain under
//! option (b): a batch with at least one `overlap` command would still be emitted (with those commands); a
//! batch of only `outside` commands would not. The one new batch at the start of each submission is not counted
//! here; the period's `executes` in the `tessera-cost:` line is its upper bound.
//!
//! Cost: one classification per batched command (at most four `WrittenSet::overlaps` lookups) and six relaxed
//! atomic adds per emitted batch.
//!
//! // shortcut: the classification trusts the written sets as `hoist` sees them and shares `hoist`'s own rule
//! (its doc comment): a draw or mesh dispatch that writes through an unordered view into a later command's
//! range inside one stretch is not in the sets, so `outside` can name a command whose range is in truth
//! written. What would break: option (b) built on these counts alone could clamp such a command at submission
//! start and read the bytes from before that draw.

use crate::indirect::WrittenSet;
use std::sync::atomic::{AtomicU64, Ordering};

/// The first word of the line, for `grep`.
pub const PREFIX: &str = "tessera-clamp:";

/// Which side of the written sets one batched indirect command falls on (`docs/research/43` option (b)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The argument range and the count word (when counted) lie outside both written sets: the command could be
    /// clamped once at the start of the submission.
    OutsideSets,
    /// The argument range or the count word overlaps a written set: the command needs the clamp where it is.
    Overlap,
}

/// One batched command's verdict: its [`Class`], and whether it has a count word at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    /// The command's class.
    pub class: Class,
    /// The command is counted: it has a count word, whose overlap with the written sets today's writability
    /// test (`gpu_args`, `lists.rs`) never checks.
    pub counted: bool,
}

/// Classifies one batched command: `args` is `(address, length)` of the argument records, `count` the count
/// word's address when the command is counted (the word is 4 bytes). A range is outside when it shares no byte
/// with either set.
pub fn classify(args: (u64, u64), count: Option<u64>, written: &WrittenSet, uav: &WrittenSet) -> Verdict {
    let touches = |start: u64, len: u64| written.overlaps(start, len) || uav.overlaps(start, len);
    let class = if touches(args.0, args.1) || count.is_some_and(|c| touches(c, 4)) { Class::Overlap } else { Class::OutsideSets };
    Verdict { class, counted: count.is_some() }
}

/// One clamp batch's classification, collected while the batch is built and committed only when the batch is
/// emitted (a full entry table abandons the batch; those commands take the per-command path, so they are not
/// counted as batched).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// Class-(1) commands: outside both written sets.
    outside: u64,
    /// Class-(2) commands: overlapping a written set.
    overlap: u64,
    /// Commands with a count word.
    count_unchecked: u64,
}

impl Batch {
    /// Adds one command's verdict.
    pub fn add(&mut self, v: Verdict) {
        match v.class {
            Class::OutsideSets => self.outside += 1,
            Class::Overlap => self.overlap += 1,
        }
        self.count_unchecked += u64::from(v.counted);
    }

    /// How many commands the batch classified.
    pub fn commands(&self) -> u64 {
        self.outside + self.overlap
    }

    /// True when the batch holds at least one class-(2) command: under option (b) it would still be emitted,
    /// with those commands. A batch of only class-(1) commands would not be emitted at all.
    pub fn remains(&self) -> bool {
        self.overlap > 0
    }
}

/// The counters of one period.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Clamp batches emitted (`hoist` in `lists.rs`).
    pub batches: u64,
    /// Indirect commands those batches bounded.
    pub commands: u64,
    /// Class (1): argument range and count word both outside the written sets.
    pub outside: u64,
    /// Class (2): argument range or count word overlapping a written set.
    pub overlap: u64,
    /// Commands with a count word, which today's writability test does not look at.
    pub count_unchecked: u64,
    /// Batches holding at least one class-(2) command: what would remain of the batches under option (b).
    pub batches_left: u64,
}

/// One counter cell per figure of the line, in the order the line prints them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fig {
    Batches,
    Commands,
    Outside,
    Overlap,
    CountUnchecked,
    BatchesLeft,
}

/// Number of figures.
const FIGS: usize = Fig::BatchesLeft as usize + 1;

static CELLS: [AtomicU64; FIGS] = [const { AtomicU64::new(0) }; FIGS];

#[inline]
fn add(f: Fig, v: u64) {
    CELLS[f as usize].fetch_add(v, Ordering::Relaxed);
}

/// Notes one emitted clamp batch: its commands' classes, and whether the batch would remain under option (b).
pub fn note_batch(b: &Batch) {
    add(Fig::Batches, 1);
    add(Fig::Commands, b.commands());
    add(Fig::Outside, b.outside);
    add(Fig::Overlap, b.overlap);
    add(Fig::CountUnchecked, b.count_unchecked);
    add(Fig::BatchesLeft, u64::from(b.remains()));
}

/// Drains the counters into the tally of the period since the last call.
fn drain() -> Tally {
    let swap = |f: Fig| CELLS[f as usize].swap(0, Ordering::Relaxed);
    Tally {
        batches: swap(Fig::Batches),
        commands: swap(Fig::Commands),
        outside: swap(Fig::Outside),
        overlap: swap(Fig::Overlap),
        count_unchecked: swap(Fig::CountUnchecked),
        batches_left: swap(Fig::BatchesLeft),
    }
}

/// The line for the period since the last call, or `None` when no clamp batch was emitted.
pub fn take_line(at_present: u64, presents: u64) -> Option<String> {
    format_line(at_present, presents, &drain())
}

/// The text of the line for one period's tally: `None` when the period emitted no clamp batch.
pub fn format_line(at_present: u64, presents: u64, t: &Tally) -> Option<String> {
    if t.batches == 0 {
        return None;
    }
    Some(format!(
        "{PREFIX} at_present={at_present} presents={presents} batches={} commands={} outside={} overlap={} count_unchecked={} batches_left={}",
        t.batches, t.commands, t.outside, t.overlap, t.count_unchecked, t.batches_left
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two written sets built from `(address, length)` ranges.
    fn sets(written: &[(u64, u64)], uav: &[(u64, u64)]) -> (WrittenSet, WrittenSet) {
        let mut w = WrittenSet::default();
        for &(a, l) in written {
            w.add(a, l);
        }
        let mut u = WrittenSet::default();
        for &(a, l) in uav {
            u.add(a, l);
        }
        (w, u)
    }

    #[test]
    fn ranges_outside_both_sets_are_class_outside() {
        let (w, u) = sets(&[(0x1000, 0x100)], &[(0x8000, 0x1000)]);
        // The argument records sit between the two sets, the count word after the second.
        assert_eq!(classify((0x2000, 0x800), Some(0x9000), &w, &u), Verdict { class: Class::OutsideSets, counted: true });
        // An uncounted command needs only its argument range outside.
        assert_eq!(classify((0x2000, 0x800), None, &w, &u), Verdict { class: Class::OutsideSets, counted: false });
    }

    #[test]
    fn an_argument_range_touching_either_set_is_class_overlap() {
        let (w, u) = sets(&[(0x1000, 0x100)], &[(0x8000, 0x1000)]);
        // At the start, the middle and the last byte of a written range, in each set.
        for a in [0x1000, 0x1050, 0x10fc] {
            assert_eq!(classify((a, 8), None, &w, &u).class, Class::Overlap, "written set, {a:#x}");
        }
        for a in [0x8000, 0x8abc, 0x8ffc] {
            assert_eq!(classify((a, 8), None, &w, &u).class, Class::Overlap, "uav set, {a:#x}");
        }
        // A range that starts before a set and ends inside it overlaps too.
        assert_eq!(classify((0xf80, 0x100), None, &w, &u).class, Class::Overlap);
    }

    #[test]
    fn ranges_that_share_no_byte_with_a_set_stay_outside() {
        let (w, u) = sets(&[(0x1000, 0x100)], &[]);
        // Adjacent on either side: [0x1100, ...) and (..., 0x1000).
        assert_eq!(classify((0x1100, 0x800), Some(0x1100), &w, &u).class, Class::OutsideSets);
        assert_eq!(classify((0x800, 0x800), None, &w, &u).class, Class::OutsideSets);
    }

    #[test]
    fn a_count_word_overlapping_a_set_is_class_overlap_even_with_the_arguments_outside() {
        let (w, u) = sets(&[], &[(0x8000, 0x10)]);
        // The 4-byte count word lands inside the set at its start, middle and end; the argument range does not.
        for c in [0x8000, 0x8008, 0x800c] {
            assert_eq!(classify((0x2000, 0x800), Some(c), &w, &u), Verdict { class: Class::Overlap, counted: true }, "{c:#x}");
        }
        // One byte past the set's end shares no byte with it.
        assert_eq!(classify((0x2000, 0x800), Some(0x8010), &w, &u).class, Class::OutsideSets);
    }

    #[test]
    fn every_counted_command_counts_as_unchecked_whether_or_not_it_overlaps() {
        let (w, u) = sets(&[(0x1000, 0x100)], &[]);
        // A count word in no set and one inside the argument range's own overlap: both counted.
        assert!(classify((0x2000, 0x800), Some(0x3000), &w, &u).counted);
        assert!(classify((0x1000, 0x10), Some(0x1000), &w, &u).counted);
        // An uncounted command has no count word, so the gap cannot matter for it.
        assert!(!classify((0x2000, 0x800), None, &w, &u).counted);
    }

    #[test]
    fn a_batch_would_remain_only_with_an_overlap_command() {
        let mut b = Batch::default();
        b.add(Verdict { class: Class::OutsideSets, counted: true });
        b.add(Verdict { class: Class::OutsideSets, counted: false });
        assert_eq!((b.commands(), b.remains()), (2, false));
        b.add(Verdict { class: Class::Overlap, counted: true });
        assert_eq!((b.commands(), b.remains()), (3, true));
    }

    #[test]
    fn the_line_holds_the_period_s_figures() {
        let t = Tally { batches: 12, commands: 46, outside: 40, overlap: 6, count_unchecked: 9, batches_left: 3 };
        assert_eq!(
            format_line(961, 60, &t).expect("a line"),
            "tessera-clamp: at_present=961 presents=60 batches=12 commands=46 outside=40 overlap=6 \
             count_unchecked=9 batches_left=3"
        );
        // A period that emitted no clamp batch prints nothing.
        assert!(format_line(961, 60, &Tally::default()).is_none());
    }

    #[test]
    fn the_line_holds_only_its_own_period() {
        let _ = take_line(0, 0);
        let mut b = Batch::default();
        b.add(Verdict { class: Class::OutsideSets, counted: false });
        b.add(Verdict { class: Class::OutsideSets, counted: true });
        note_batch(&b);
        note_batch(&b);
        let line = take_line(961, 60).expect("a line");
        assert!(line.contains("batches=2 commands=4 outside=4 overlap=0"), "{line}");
        assert!(line.contains("count_unchecked=2 batches_left=0"), "{line}");
        // Nothing noted after the line: the next period has none.
        assert!(take_line(1021, 60).is_none());
    }
}
