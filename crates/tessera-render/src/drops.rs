//! Why draws and dispatches were dropped, counted by cause and side: one `tessera-drops:` line per period (the same
//! period as `tessera-cost:` and `tessera-stage:`, `TESSERA_LIVE_COST_EVERY`).
//!
//! The free-text reasons of `Stats::reasons` and the first-reason lists of the present line stay as they are; this module
//! adds one short stable key per cause, so a whole period can be counted without keeping strings. `drop_call`
//! (`lists.rs`) also counts drops of calls that are not draws or dispatches (a failed index or vertex buffer bind, clears,
//! copies and memory writes), which the keys here do not cover: `dropped` in the line is that whole total, so
//! `graphics + compute` can be less than it.
//!
//! Two keys are splits of what one key counted before, so the line alone can tell the cases apart without the
//! free-text reasons (those print only for a run's first presents): `mesh_pipeline_unresolved` (the pipeline did not
//! resolve: not built yet, failed or never created) is apart from `no_mesh_shader` (a resolved pipeline built without
//! a mesh stage), and `indirect_topology_17`, `_18` and `_19` name the console topology that dropped. Both splits were
//! asked for by `docs/research/40-dropped-draws.md` sections 1 and 2.
//!
//! Cost: one relaxed atomic add on the drop path and nothing when nothing is dropped; the live thread drains the
//! atomics when it writes the line, so the counts are of the period, never cumulative.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

/// The first word of the line, for `grep`.
pub const PREFIX: &str = "tessera-drops:";

/// Which side a dropped draw or dispatch belonged to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// A draw (a mesh dispatch counts as a draw).
    Graphics,
    /// A dispatch.
    Compute,
}

/// One key per cause that drops a draw or a dispatch, in the order the line lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Key {
    /// The pipeline is not built yet (live mode does not wait).
    PipelineUnready,
    /// A dispatch counted in threads whose pipeline could not be resolved or whose local size could not be read.
    PipelineUnresolved,
    /// The pipeline failed to build or was never created.
    PipelineFailed,
    /// The bound pipeline is of the other kind (graphics bound for a dispatch, or the reverse).
    PipelineKind,
    /// The live preflight refused the draw (an attachment's sample count or resource flags).
    PreflightRefused,
    /// A root view holds an address outside the title range.
    RootViewBad,
    /// A root table handle lies outside the bound heaps or past the host descriptor arrays.
    RootTableBad,
    /// A user data word lies past the words a shader of that kind may read.
    UserDataLimit,
    /// A draw with no render target bound.
    NoRenderTarget,
    /// A shader reads the descriptor heap and none is set.
    HeapUnset,
    /// The descriptor heap has no host buffer.
    DescNoHost,
    /// The host descriptor buffers are too small for the pipeline's set layouts.
    DescTooSmall,
    /// A mesh dispatch (direct or indirect) with a resolved pipeline that was built without a mesh stage.
    NoMeshShader,
    /// An indirect mesh dispatch whose pipeline did not resolve: not built yet (live mode does not wait), failed
    /// or never created. The direct dispatch resolves in `prepare` first, which counts these as `pipeline_unready`
    /// or `pipeline_failed`.
    MeshPipelineUnresolved,
    /// A rewritten topology reads the index buffer on the CPU and it is not readable.
    RewriteIndexUnreadable,
    /// No scratch ring exists for a rewritten topology.
    RewriteNoScratch,
    /// The scratch ring for rewritten topologies is full.
    RewriteScratchFull,
    /// A rectangle list draw reaches a negative vertex.
    NegativeVertex,
    /// The indirect record stride is below the argument type's size or not a multiple of 4.
    IndirectStride,
    /// An indirect draw with a console topology the rewrite does not carry over (a rewriting value with no key of
    /// its own; no such value today).
    IndirectTopology,
    /// An indirect draw with console topology 17, rectangle list.
    IndirectTopology17,
    /// An indirect draw with console topology 18, line loop.
    IndirectTopology18,
    /// An indirect draw with console topology 19, quad list.
    IndirectTopology19,
    /// An indirect command whose arguments the GPU may write, in CPU mode.
    IndirectWritten,
    /// An indirect argument or count buffer lies outside the mirror.
    IndirectOutsideMirror,
    /// The GPU argument clamp is not available.
    NoGpuClamp,
    /// The indirect records do not fit the clamp's scratch buffer.
    ClampScratchFull,
    /// The clamp's entry table is full.
    ClampTableFull,
    /// The debug draw limit (`TESSERA_MAX_DRAWS` / `TESSERA_SKIP_DRAWS`).
    DebugLimit,
    /// A debug skip switch (`TESSERA_SKIP_PASS_KIND` and kin) left the call out.
    DebugSkip,
    /// A dropped draw or dispatch whose cause has no key of its own.
    Other,
}

/// Number of keys.
pub const KEYS: usize = Key::Other as usize + 1;

/// The keys' names in the line, in enum order.
const NAMES: [&str; KEYS] = [
    "pipeline_unready",
    "pipeline_unresolved",
    "pipeline_failed",
    "pipeline_kind",
    "preflight_refused",
    "root_view_bad",
    "root_table_bad",
    "user_data_limit",
    "no_render_target",
    "heap_unset",
    "desc_no_host",
    "desc_too_small",
    "no_mesh_shader",
    "mesh_pipeline_unresolved",
    "rewrite_index_unreadable",
    "rewrite_no_scratch",
    "rewrite_scratch_full",
    "negative_vertex",
    "indirect_stride",
    "indirect_topology",
    "indirect_topology_17",
    "indirect_topology_18",
    "indirect_topology_19",
    "indirect_written",
    "indirect_outside_mirror",
    "no_gpu_clamp",
    "clamp_scratch_full",
    "clamp_table_full",
    "debug_limit",
    "debug_skip",
    "other",
];

impl Key {
    /// The key's name in the line.
    pub const fn name(self) -> &'static str {
        NAMES[self as usize]
    }
}

/// The counters of one period: one per key and side.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Per key: the graphics count, then the compute count.
    counts: [[u64; 2]; KEYS],
}

impl Tally {
    /// Counts one dropped call of `key` and `side`.
    pub fn note(&mut self, key: Key, side: Side) {
        self.counts[key as usize][side as usize] += 1;
    }

    /// One key's count for one side.
    pub fn get(&self, key: Key, side: Side) -> u64 {
        self.counts[key as usize][side as usize]
    }

    /// The sum over the keys of one side.
    fn total(&self, side: Side) -> u64 {
        self.counts.iter().map(|c| c[side as usize]).sum()
    }

    /// True when any key holds a count.
    fn any(&self) -> bool {
        self.counts.iter().any(|c| c[0] > 0 || c[1] > 0)
    }
}

/// The counters, one cell per key and side.
static CELLS: [AtomicU64; KEYS * 2] = [const { AtomicU64::new(0) }; KEYS * 2];

/// Counts one dropped draw or dispatch: one relaxed add, no allocation.
#[inline]
pub fn note(key: Key, side: Side) {
    CELLS[key as usize * 2 + side as usize].fetch_add(1, Ordering::Relaxed);
}

/// Drains the counters into the tally of the period since the last call.
fn drain() -> Tally {
    let mut t = Tally::default();
    for (k, row) in t.counts.iter_mut().enumerate() {
        for (s, c) in row.iter_mut().enumerate() {
            *c = CELLS[k * 2 + s].swap(0, Ordering::Relaxed);
        }
    }
    t
}

/// The line for the period since the last call, or `None` when the period dropped nothing. `issued` and `dropped` are
/// the period's deltas of the same-named figures of the `tessera-cost:` line.
pub fn take_line(at_present: u64, presents: u64, issued: u64, dropped: u64) -> Option<String> {
    let t = drain();
    format_line(at_present, presents, issued, dropped, &t)
}

/// The text of the line for one period's tally: one `key=graphics/compute` pair per key that dropped anything, in enum
/// order. `None` when nothing was dropped.
pub fn format_line(at_present: u64, presents: u64, issued: u64, dropped: u64, t: &Tally) -> Option<String> {
    if dropped == 0 && !t.any() {
        return None;
    }
    let mut s = format!("{PREFIX} at_present={at_present} presents={presents} issued={issued} dropped={dropped}");
    let _ = write!(s, " graphics={} compute={}", t.total(Side::Graphics), t.total(Side::Compute));
    for (k, name) in NAMES.iter().enumerate() {
        let (g, c) = (t.counts[k][Side::Graphics as usize], t.counts[k][Side::Compute as usize]);
        if g == 0 && c == 0 {
            continue;
        }
        let _ = write!(s, " {name}={g}/{c}");
    }
    Some(s)
}

/// The counts of the period so far, graphics and compute together, per key and with the key's name, without draining them
/// (read-only, for the HUD). They restart from zero when the period line drains them.
pub fn peek() -> [(&'static str, u64); KEYS] {
    std::array::from_fn(|k| (NAMES[k], CELLS[k * 2].load(Ordering::Relaxed) + CELLS[k * 2 + 1].load(Ordering::Relaxed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_has_a_distinct_name() {
        assert_eq!(Key::PipelineUnready.name(), "pipeline_unready");
        assert_eq!(Key::Other.name(), "other");
        assert_eq!(NAMES.len(), KEYS);
        for (i, a) in NAMES.iter().enumerate() {
            assert!(!a.is_empty());
            for b in NAMES.iter().skip(i + 1) {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn counting_splits_by_key_and_side() {
        let mut t = Tally::default();
        t.note(Key::PipelineUnready, Side::Graphics);
        t.note(Key::PipelineUnready, Side::Graphics);
        t.note(Key::PipelineUnready, Side::Compute);
        t.note(Key::RootViewBad, Side::Graphics);
        assert_eq!(t.get(Key::PipelineUnready, Side::Graphics), 2);
        assert_eq!(t.get(Key::PipelineUnready, Side::Compute), 1);
        assert_eq!(t.get(Key::RootViewBad, Side::Graphics), 1);
        assert_eq!(t.get(Key::RootViewBad, Side::Compute), 0);
        assert_eq!(t.get(Key::Other, Side::Graphics), 0);
        assert_eq!((t.total(Side::Graphics), t.total(Side::Compute)), (3, 1));
    }

    #[test]
    fn line_lists_non_zero_keys_as_graphics_compute_pairs() {
        let mut t = Tally::default();
        t.note(Key::PipelineUnready, Side::Graphics);
        t.note(Key::PipelineUnready, Side::Graphics);
        t.note(Key::PipelineUnresolved, Side::Compute);
        t.note(Key::DebugLimit, Side::Compute);
        let line = format_line(61, 60, 10_000, 335, &t).expect("a line");
        assert_eq!(
            line,
            "tessera-drops: at_present=61 presents=60 issued=10000 dropped=335 graphics=2 compute=2 \
             pipeline_unready=2/0 pipeline_unresolved=0/1 debug_limit=0/1"
        );
        // A key that dropped nothing is left out, on both sides.
        assert!(!line.contains("root_view_bad"));
        assert!(!line.contains("other"));
    }

    #[test]
    fn the_split_keys_print_one_pair_each() {
        // research/40 sections 1 and 2: one pair per key, so a period line tells a pipeline that did not
        // resolve from one built without a mesh stage, and one console topology from another.
        let mut t = Tally::default();
        t.note(Key::MeshPipelineUnresolved, Side::Graphics);
        t.note(Key::NoMeshShader, Side::Graphics);
        t.note(Key::IndirectTopology17, Side::Graphics);
        t.note(Key::IndirectTopology18, Side::Graphics);
        t.note(Key::IndirectTopology19, Side::Compute);
        let line = format_line(961, 60, 146_768, 8_568, &t).expect("a line");
        assert_eq!(
            line,
            "tessera-drops: at_present=961 presents=60 issued=146768 dropped=8568 graphics=4 compute=1 \
             no_mesh_shader=1/0 mesh_pipeline_unresolved=1/0 indirect_topology_17=1/0 \
             indirect_topology_18=1/0 indirect_topology_19=0/1"
        );
        // The shared key stays out of the line when only the split keys dropped.
        assert!(!line.contains("indirect_topology="), "{line}");
    }

    #[test]
    fn nothing_dropped_is_no_line_and_drops_of_other_calls_still_print_the_totals() {
        assert!(format_line(61, 60, 100, 0, &Tally::default()).is_none());
        // `dropped` also counts drops of calls that are not draws or dispatches; no key covers those.
        let line = format_line(61, 60, 100, 5, &Tally::default()).expect("a line");
        assert_eq!(line, "tessera-drops: at_present=61 presents=60 issued=100 dropped=5 graphics=0 compute=0");
    }

    #[test]
    fn the_line_holds_only_the_drops_of_its_own_period() {
        let _ = take_line(0, 0, 0, 0);
        note(Key::PipelineUnready, Side::Graphics);
        note(Key::PipelineUnresolved, Side::Compute);
        note(Key::PipelineUnresolved, Side::Compute);
        let line = take_line(61, 60, 500, 3).expect("a line");
        assert!(line.contains("pipeline_unready=1/0"), "{line}");
        assert!(line.contains("pipeline_unresolved=0/2"), "{line}");
        // Nothing noted after the line: the next period has none.
        assert!(take_line(121, 60, 0, 0).is_none());
        note(Key::PreflightRefused, Side::Graphics);
        let line = take_line(121, 60, 10, 1).expect("a line");
        assert!(line.contains("preflight_refused=1/0"), "{line}");
        assert!(!line.contains("pipeline_unready"), "{line}");
        assert!(!line.contains("pipeline_unresolved"), "{line}");
    }
}
