//! Who asks the copy stage for title memory: one counter set per call site, printed per period as a `tessera-stage:` line.
//!
//! A caller that reaches [`crate::world::World::stage`] (through `gpu_view`, `ensure_range`, `materialize`, `read`,
//! `read_lenient`, `for_each_part` or `fully_shown`) names itself with [`enter`] first; the guard it gets back restores the
//! previous name when it is dropped. The world adds the figures of each staging call to the counters of the current site
//! ([`note`]). All counters are relaxed atomics: no lock and no allocation on the staging path.
//!
//! Per site and period: `calls` (staging calls), `asked` (slots the calls named, repeats included), `read` (slots whose bytes
//! the stage read), `changed` (of those, different from the last copy), `ms` (wall time inside the stage) and `max` (the
//! largest single range asked, in slots), `reread` (slots read that an earlier submission of the same present had read) and
//! `reread_changed` (of those, slots whose title bytes had changed since, with the same page shown: what a once-per-present
//! rule would have served stale). Every `tessera-stage:` line holds the deltas of its period, like `tessera-cost:`.

use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// The first word of the line, for `grep`.
pub const PREFIX: &str = "tessera-stage:";

/// A place that asks for title memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Site {
    /// A caller that has not named itself.
    Other,
    /// `SetIndexBuffer`: the whole view as declared.
    IndexBind,
    /// `SetVertexBuffers`: each view as declared.
    VertexBind,
    /// A draw rewrite (quads, loops, rectangles) that reads indices or vertices on the CPU.
    DrawRead,
    /// A root view whose kind the shader does not settle (the rest of the buffer resource that holds the address).
    RootView,
    /// A buffer descriptor written into the host descriptor buffer (constant, SRV or UAV view): the view's range.
    DescBuffer,
    /// The comparison of a view heap against its mirror: the whole heap.
    DescHeap,
    /// The comparison of a sampler heap against its mirror: the whole heap.
    SamplerHeap,
    /// First conversion of a texture, and the hash taken to watch it.
    TexConvert,
    /// The refresh pass over watched textures.
    TexRefresh,
    /// Indirect arguments (clamp, count, CPU read).
    Indirect,
    /// A memory write or a buffer copy recorded for the GPU.
    CopyWrite,
    /// A texture copy to or from a buffer.
    TexCopy,
    /// A root view the shader reads as a constant buffer: at most 64 KiB (`rootwin`).
    RootCbv,
    /// A root view the shader reads as a buffer SRV: the rest of the buffer resource.
    RootSrv,
    /// A root view the shader reads as a buffer UAV: the rest of the buffer resource.
    RootUav,
}

/// Number of sites.
pub const COUNT: usize = Site::RootUav as usize + 1;

const NAMES: [&str; COUNT] = ["other", "ib_bind", "vb_bind", "draw_read", "root_view", "desc_buffer", "desc_heap", "sampler_heap", "tex_convert", "tex_refresh", "indirect", "copy_write", "tex_copy", "root_cbv", "root_srv", "root_uav"];

impl Site {
    /// Every site, in index order.
    pub const ALL: [Site; COUNT] = [
        Site::Other,
        Site::IndexBind,
        Site::VertexBind,
        Site::DrawRead,
        Site::RootView,
        Site::DescBuffer,
        Site::DescHeap,
        Site::SamplerHeap,
        Site::TexConvert,
        Site::TexRefresh,
        Site::Indirect,
        Site::CopyWrite,
        Site::TexCopy,
        Site::RootCbv,
        Site::RootSrv,
        Site::RootUav,
    ];

    /// The site called `name` in the line.
    pub fn from_name(name: &str) -> Option<Site> {
        NAMES.iter().position(|n| *n == name).map(|i| Site::ALL[i])
    }

    /// The name used in the line.
    pub fn name(self) -> &'static str {
        NAMES[self as usize]
    }
}

// Per site: calls, asked, read, changed, ns, reread, reread_changed, max (the last is not a delta).
const FIELDS: usize = 8;
static CUR: AtomicUsize = AtomicUsize::new(0);
static CELLS: [AtomicU64; COUNT * FIELDS] = [const { AtomicU64::new(0) }; COUNT * FIELDS];
static LAST: Mutex<[u64; COUNT * FIELDS]> = Mutex::new([0; COUNT * FIELDS]);

/// Keeps a site name until dropped, then restores the one before.
pub struct Guard(usize);

/// Names the caller until the guard is dropped.
#[inline]
pub fn enter(site: Site) -> Guard {
    Guard(CUR.swap(site as usize, Ordering::Relaxed))
}

impl Drop for Guard {
    fn drop(&mut self) {
        CUR.store(self.0, Ordering::Relaxed);
    }
}

/// Runs `f` under the name `site`.
#[inline]
pub fn with<T>(site: Site, f: impl FnOnce() -> T) -> T {
    let _g = enter(site);
    f()
}

/// The site the current caller named.
#[inline]
pub fn current() -> Site {
    Site::ALL[CUR.load(Ordering::Relaxed).min(COUNT - 1)]
}

/// Adds one staging call to the current site: the slots it named, and what the stage did (the growth of its own counters).
/// `reread` counts slots read that an earlier submission of the same present had read already, `reread_changed` of those the
/// ones whose title bytes differed from that read (same page shown).
#[inline]
pub fn note(asked: u64, read: u64, changed: u64, ns: u64, reread: u64, reread_changed: u64) {
    let b = CUR.load(Ordering::Relaxed).min(COUNT - 1) * FIELDS;
    CELLS[b].fetch_add(1, Ordering::Relaxed);
    CELLS[b + 1].fetch_add(asked, Ordering::Relaxed);
    CELLS[b + 2].fetch_add(read, Ordering::Relaxed);
    CELLS[b + 3].fetch_add(changed, Ordering::Relaxed);
    CELLS[b + 4].fetch_add(ns, Ordering::Relaxed);
    if reread != 0 {
        CELLS[b + 5].fetch_add(reread, Ordering::Relaxed);
        CELLS[b + 6].fetch_add(reread_changed, Ordering::Relaxed);
    }
    CELLS[b + 7].fetch_max(asked, Ordering::Relaxed);
}

/// The line for the period since the last call (deltas; `max` is the largest range of the period), or `None` when no site
/// asked for anything.
pub fn take_line(at_present: u64, presents: u64) -> Option<String> {
    let mut last = LAST.lock().ok()?;
    let mut s = format!("{PREFIX} at_present={at_present} presents={presents}");
    let mut any = false;
    for (i, name) in NAMES.iter().enumerate() {
        let b = i * FIELDS;
        let now: Vec<u64> = (0..FIELDS - 1).map(|k| CELLS[b + k].load(Ordering::Relaxed)).collect();
        let d: Vec<u64> = (0..FIELDS - 1).map(|k| now[k].saturating_sub(last[b + k])).collect();
        for (k, v) in now.iter().enumerate() {
            last[b + k] = *v;
        }
        let max = CELLS[b + 7].swap(0, Ordering::Relaxed);
        if d[0] == 0 {
            continue;
        }
        any = true;
        // name=calls/asked/read/changed/ms/max/reread/reread_changed
        let _ = write!(s, " {name}={}/{}/{}/{}/{:.1}/{max}/{}/{}", d[0], d[1], d[2], d[3], d[4] as f64 / 1e6, d[5], d[6]);
    }
    any.then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_restores_the_previous_site_and_the_line_holds_deltas() {
        let _ = take_line(0, 0);
        {
            let _a = enter(Site::RootView);
            note(2960, 2960, 5, 3_000_000, 100, 4);
            {
                let _b = enter(Site::IndexBind);
                note(7, 7, 0, 100_000, 0, 0);
            }
            note(10, 10, 1, 0, 3, 1);
        }
        let line = take_line(1, 60).expect("a line");
        assert!(line.starts_with("tessera-stage: at_present=1 presents=60"));
        assert!(line.contains(" root_view=2/2970/2970/6/3.0/2960/103/5"), "{line}");
        assert!(line.contains(" ib_bind=1/7/7/0/0.1/7/0/0"), "{line}");
        // The second line holds nothing of the first period.
        assert!(take_line(61, 60).is_none_or(|l| !l.contains(" root_view=")));
        assert_eq!(CUR.load(Ordering::Relaxed), 0);
    }
}
