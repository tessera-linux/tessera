//! One `tessera-pool:` line per period (the same period as `tessera-cost:` and `tessera-drops:`,
//! `TESSERA_LIVE_COST_EVERY`), shared mode only. The figures are the deltas of the pool mirror's own
//! counters (`tessera_pool::MirrorStats`), to test whether pooled ranges reach the GPU unbound:
//!
//! - `ensured` / `already_bound`: page binds queued by the renderer's `gpu_view_shared` calls (and, with
//!   `TESSERA_POOL_KEEP_BINDS=1`, by remaps), and page checks that found the slot bound to the right page;
//! - `skipped_unbinds`: unmaps whose null bind was not queued (`TESSERA_POOL_KEEP_BINDS=1`);
//! - `unbinds_of_bound`: null binds queued for a slot that had a bind;
//! - `remaps_after_bind`: maps of a slot that had a bind;
//! - `views`: `gpu_view_shared` calls; `unbound_at_use`: those that named at least one pooled slot that was not
//!   bound to its page when the call looked.
//!
//! Cost: one pool lock and a copy of the counters per period; nothing per call beyond the pool's own adds.

use std::sync::Mutex;
use tessera_pool::{MirrorStats, Pool};

/// The first word of the line, for `grep`.
pub const PREFIX: &str = "tessera-pool:";

/// The counters at the end of the previous period.
static PREV: Mutex<Option<MirrorStats>> = Mutex::new(None);

/// The line for the period since the last call, or `None` when the pool is not shared. The first call
/// reports the totals since the pool was made.
pub fn take_line(at_present: u64, presents: u64, pool: &Pool) -> Option<String> {
    if !pool.shared_mirror() {
        return None;
    }
    let now = pool.mirror_stats();
    let prev = PREV.lock().unwrap_or_else(|e| e.into_inner()).replace(now).unwrap_or_default();
    Some(format_line(at_present, presents, &delta(&now, &prev)))
}

/// `now - prev`, field by field.
fn delta(now: &MirrorStats, prev: &MirrorStats) -> MirrorStats {
    let d = |a: u64, b: u64| a.saturating_sub(b);
    MirrorStats {
        ensured_pages: d(now.ensured_pages, prev.ensured_pages),
        already_bound: d(now.already_bound, prev.already_bound),
        skipped_unbinds: d(now.skipped_unbinds, prev.skipped_unbinds),
        paced_chunks: d(now.paced_chunks, prev.paced_chunks),
        unbinds_of_bound: d(now.unbinds_of_bound, prev.unbinds_of_bound),
        remaps_after_bind: d(now.remaps_after_bind, prev.remaps_after_bind),
        shared_views: d(now.shared_views, prev.shared_views),
        shared_unbound_at_use: d(now.shared_unbound_at_use, prev.shared_unbound_at_use),
    }
}

/// The text of the line for one period's deltas.
pub fn format_line(at_present: u64, presents: u64, t: &MirrorStats) -> String {
    format!(
        "{PREFIX} at_present={at_present} presents={presents} ensured={} already_bound={} skipped_unbinds={} unbinds_of_bound={} remaps_after_bind={} views={} unbound_at_use={}",
        t.ensured_pages, t.already_bound, t.skipped_unbinds, t.unbinds_of_bound, t.remaps_after_bind, t.shared_views, t.shared_unbound_at_use
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_holds_the_period_s_figures() {
        let t = MirrorStats { ensured_pages: 5, already_bound: 90, skipped_unbinds: 2, unbinds_of_bound: 3, remaps_after_bind: 4, shared_views: 40, shared_unbound_at_use: 6, ..Default::default() };
        assert_eq!(
            format_line(961, 60, &t),
            "tessera-pool: at_present=961 presents=60 ensured=5 already_bound=90 skipped_unbinds=2 unbinds_of_bound=3 remaps_after_bind=4 views=40 unbound_at_use=6"
        );
    }

    #[test]
    fn a_delta_is_the_difference_and_never_negative() {
        let a = MirrorStats { ensured_pages: 7, shared_views: 3, ..Default::default() };
        let b = MirrorStats { ensured_pages: 10, shared_views: 2, ..Default::default() };
        let d = delta(&b, &a);
        assert_eq!((d.ensured_pages, d.shared_views), (3, 0));
    }
}
