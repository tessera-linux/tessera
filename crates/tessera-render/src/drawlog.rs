//! Per-draw log of the live path (`TESSERA_LIVE_DRAWLOG`), for the first look at what the title's own frames hand the renderer.
//!
//! `TESSERA_LIVE_DRAWLOG=N` logs the draws and dispatches of the first N presents, `A:B` those of presents A up to but not
//! including B (presents are counted from 0; the draws of an `Execute` belong to the present that follows it). Off when the
//! variable is unset: the cost is one relaxed atomic load per draw. Every line starts with `tessera-draw:`; texture lines
//! start with `tessera-tex:`; at most [`MAX_LINES`] lines are printed.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tessera_proto::ObjectId;

/// Lines printed in all, so a long window cannot flood the log.
pub const MAX_LINES: u64 = 6000;
/// Limit full image readbacks of intermediate targets at a single present.
pub(crate) const MAX_TARGETS: usize = 8;

/// A draw recorded before the submission synchronizes its descriptor heaps.
pub(crate) struct Draw {
    pub text: String,
    pub heap: Option<ObjectId>,
    /// (Root table, SRV/UAV kind, offset within the table, resolved heap slot).
    pub slots: Vec<(u8, u8, u32, Option<u32>)>,
    pub targets: Vec<ObjectId>,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PRESENT: AtomicU64 = AtomicU64::new(0);
static LINES: AtomicU64 = AtomicU64::new(0);

/// The window of presents `[from, to)` from the environment.
pub fn window() -> Option<(u64, u64)> {
    static W: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    *W.get_or_init(|| {
        let v = std::env::var("TESSERA_LIVE_DRAWLOG").ok()?;
        match v.split_once(':') {
            Some((a, b)) => Some((a.trim().parse().ok()?, b.trim().parse().ok()?)),
            None => Some((0, v.trim().parse().ok()?)),
        }
    })
}

/// The switch is set.
pub fn enabled() -> bool {
    window().is_some()
}

/// Tells the log how many presents were processed so far; draws are logged while that number is inside the window.
pub fn set_present(processed: u64) {
    let Some((a, b)) = window() else { return };
    PRESENT.store(processed, Ordering::Relaxed);
    ACTIVE.store(processed >= a && processed < b && LINES.load(Ordering::Relaxed) < MAX_LINES, Ordering::Relaxed);
}

/// Draws are being logged now.
#[inline]
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed) && has_room()
}

pub(crate) fn has_room() -> bool {
    LINES.load(Ordering::Relaxed) < MAX_LINES
}

/// Books a line now so queued draw reports also count against the cap.
pub(crate) fn reserve() -> bool {
    LINES.fetch_add(1, Ordering::Relaxed) < MAX_LINES
}

/// `TESSERA_LIVE_DRAWLOG_MATCH=<text>`: only draw and dispatch lines that contain the text are kept (for example `1x1 flags`
/// for draws into 1x1 targets), so a window of whole world presents fits the line cap. Unset or empty keeps every line.
pub(crate) fn matches(line: &str) -> bool {
    static WANT: OnceLock<String> = OnceLock::new();
    let want = WANT.get_or_init(|| std::env::var("TESSERA_LIVE_DRAWLOG_MATCH").unwrap_or_default());
    match_text(want, line)
}

fn match_text(want: &str, line: &str) -> bool {
    want.is_empty() || line.contains(want)
}

/// The present number given to [`set_present`].
pub fn present() -> u64 {
    PRESENT.load(Ordering::Relaxed)
}

/// Prints one line (counted against the cap).
pub fn line(s: &str) {
    if reserve() {
        eprintln!("{s}");
    }
}

#[cfg(test)]
mod match_tests {
    #[test]
    fn an_empty_filter_keeps_every_line_and_a_text_keeps_lines_holding_it() {
        assert!(super::match_text("", "tessera-draw: p1 draw pipe 0x1"));
        assert!(super::match_text("1x1 flags", "tessera-draw: p1 draw | rt0 #1f3 R32G32B32A32_SFLOAT 1x1 flags 0x0"));
        assert!(!super::match_text("1x1 flags", "tessera-draw: p1 draw | rt0 #11a8 R8G8B8A8_SRGB 2560x1440 flags 0x0"));
    }
}
