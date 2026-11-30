//! Live copy mode: GPU copies that write title memory, landed back into the title's own memory.
//!
//! In copy mode the title's memory is copied to the GPU each submission and nothing returns. A title that
//! meters exposure into a small target and copies it into a buffer its CPU reads (`docs/research/49`, section C)
//! would read a buffer nobody wrote. With `TESSERA_LIVE_READBACK=1` (default off) the copy translation notes the
//! destination range of every copy that writes title memory ([`Pending::note`]); after the submission's fence the
//! engine reads those bytes from the GPU-side page and stores them at the title address ([`land`]).
//!
//! Ranges longer than `TESSERA_LIVE_READBACK_MAX` bytes (default 64 KiB) are counted in `readback_capped` and not
//! landed. The `tessera-readback:` line, one per period beside `tessera-drops:`, prints the period's counters.
//!
//! // shortcut: the range landed is the whole footprint of a texture-to-buffer copy (rows and the gaps between
//! them), and the bytes of a gap come from the GPU page, which holds the title's bytes as of the submission's
//! staging. A title store into the range between that staging and the landing is overwritten. What would break:
//! a title that writes a neighbouring field of the same buffer while the submission runs.
//!
//! // shortcut: every copy into title memory within the cap is landed, not only copies into a read-back heap.
//! What would break: a small copy into a GPU-only buffer writes GPU results over the title's bytes at that address
//! (the title does not read them; the next staging copies the same bytes back to the GPU).

use std::cell::RefCell;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// The first word of the line, for `grep`.
pub const PREFIX: &str = "tessera-readback:";

/// Default for `TESSERA_LIVE_READBACK_MAX`.
pub const DEFAULT_MAX: u64 = 64 * 1024;

/// Ranges kept per submission; further ones are counted as capped.
const MAX_RANGES: usize = 256;

/// Read-backs of at most this many bytes (and at least 16) feed the `rb=` field of the present trace.
const SMALL: u64 = 1024;

/// Whether `TESSERA_LIVE_READBACK=1`.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("TESSERA_LIVE_READBACK").is_ok_and(|v| v == "1"))
}

fn max_from_env() -> u64 {
    std::env::var("TESSERA_LIVE_READBACK_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_MAX)
}

/// The ranges of one submission that copies wrote in title memory.
pub struct Pending {
    on: bool,
    max: u64,
    ranges: RefCell<Vec<(u64, u64)>>,
    capped: std::cell::Cell<u64>,
}

impl Pending {
    /// From the environment.
    pub fn from_env() -> Self {
        Self::new(enabled(), max_from_env())
    }

    /// With the switch and the cap given.
    pub fn new(on: bool, max: u64) -> Self {
        Pending { on, max, ranges: RefCell::new(Vec::new()), capped: std::cell::Cell::new(0) }
    }

    /// True when read-back is on.
    pub fn on(&self) -> bool {
        self.on
    }

    /// Notes that a copy wrote `[addr, addr + len)` of title memory. Ranges above the cap are counted and dropped;
    /// the same range twice is kept once (the copy that ran last wins in the page).
    pub fn note(&self, addr: u64, len: u64) {
        if !self.on || len == 0 {
            return;
        }
        let mut r = self.ranges.borrow_mut();
        let known = r.contains(&(addr, len));
        if len > self.max || addr.checked_add(len).is_none() || (r.len() >= MAX_RANGES && !known) {
            self.capped.set(self.capped.get() + 1);
            return;
        }
        if !known {
            r.push((addr, len));
        }
    }

    /// Takes the ranges noted since the last call, and the number refused for the cap.
    pub fn take(&self) -> (Vec<(u64, u64)>, u64) {
        (std::mem::take(&mut *self.ranges.borrow_mut()), self.capped.replace(0))
    }
}

/// What one landing did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Outcome {
    /// Ranges landed whole.
    pub copies: u64,
    /// Bytes stored in title memory.
    pub bytes: u64,
    /// Ranges whose GPU bytes could not be read or whose title store was short.
    pub failed: u64,
    /// Ranges refused for the cap.
    pub capped: u64,
    /// The first 16 bytes of the last small range landed.
    pub small: Option<[u8; 16]>,
}

/// Lands `ranges`: reads each from the GPU-side page with `gpu` and stores it with `store` (which answers the bytes
/// stored). A range whose GPU bytes are missing, or whose store is short, counts as failed.
pub fn land(ranges: &[(u64, u64)], gpu: impl Fn(u64, u64) -> Option<Vec<u8>>, store: impl Fn(u64, &[u8]) -> usize) -> Outcome {
    let mut o = Outcome::default();
    for &(addr, len) in ranges {
        let Some(bytes) = gpu(addr, len).filter(|b| b.len() as u64 == len) else {
            o.failed += 1;
            continue;
        };
        let n = store(addr, &bytes);
        o.bytes += n as u64;
        if n != bytes.len() {
            o.failed += 1;
            continue;
        }
        o.copies += 1;
        crate::tee::renderer_write(addr, &bytes);
        if (16..=SMALL).contains(&len) {
            o.small = Some(bytes[..16].try_into().unwrap());
        }
    }
    o
}

static COPIES: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static CAPPED: AtomicU64 = AtomicU64::new(0);
static NS: AtomicU64 = AtomicU64::new(0);
static HAVE_RB: AtomicBool = AtomicBool::new(false);
static RB: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// Adds one landing's figures to the period's counters; `ns` is the wall time it took.
pub fn record(o: &Outcome, ns: u64) {
    COPIES.fetch_add(o.copies, Ordering::Relaxed);
    BYTES.fetch_add(o.bytes, Ordering::Relaxed);
    FAILED.fetch_add(o.failed, Ordering::Relaxed);
    CAPPED.fetch_add(o.capped, Ordering::Relaxed);
    NS.fetch_add(ns, Ordering::Relaxed);
    if let Some(b) = o.small {
        for (i, w) in RB.iter().enumerate() {
            w.store(u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]), Ordering::Relaxed);
        }
        HAVE_RB.store(true, Ordering::Relaxed);
    }
}

/// The first 16 bytes of the most recent small read-back as four `f32`, when there was one.
pub fn last_small() -> Option<[f32; 4]> {
    HAVE_RB.load(Ordering::Relaxed).then(|| std::array::from_fn(|i| f32::from_bits(RB[i].load(Ordering::Relaxed))))
}

/// The `rb=` text for the present trace: four numbers, comma separated.
pub fn format_rb(v: [f32; 4]) -> String {
    format!("{},{},{},{}", v[0], v[1], v[2], v[3])
}

/// The line for the period since the last call, or `None` when read-back is off.
pub fn take_line(at_present: u64, presents: u64) -> Option<String> {
    if !enabled() {
        return None;
    }
    Some(format_line(
        at_present,
        presents,
        COPIES.swap(0, Ordering::Relaxed),
        BYTES.swap(0, Ordering::Relaxed),
        FAILED.swap(0, Ordering::Relaxed),
        CAPPED.swap(0, Ordering::Relaxed),
        NS.swap(0, Ordering::Relaxed),
    ))
}

/// The text of the line for one period's figures.
pub fn format_line(at_present: u64, presents: u64, copies: u64, bytes: u64, failed: u64, capped: u64, ns: u64) -> String {
    let mut s = format!("{PREFIX} at_present={at_present} presents={presents}");
    let _ = write!(s, " readback_copies={copies} readback_bytes={bytes} readback_failed={failed} readback_capped={capped} readback_ms={:.2}", ns as f64 / 1e6);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::TitleSource;

    /// A title whose memory is a byte vector at address `base`.
    struct Fake {
        base: u64,
        mem: RefCell<Vec<u8>>,
    }

    impl TitleSource for Fake {
        fn read(&self, addr: u64, out: &mut [u8]) -> usize {
            let m = self.mem.borrow();
            let at = (addr - self.base) as usize;
            let n = out.len().min(m.len().saturating_sub(at));
            out[..n].copy_from_slice(&m[at..at + n]);
            n
        }

        fn write(&self, addr: u64, data: &[u8]) -> usize {
            let mut m = self.mem.borrow_mut();
            let at = (addr - self.base) as usize;
            let n = data.len().min(m.len().saturating_sub(at));
            m[at..at + n].copy_from_slice(&data[..n]);
            n
        }
    }

    #[test]
    fn ranges_are_captured_once_and_in_order() {
        let p = Pending::new(true, 4096);
        p.note(0x1000, 16);
        p.note(0x2000, 80);
        p.note(0x1000, 16);
        p.note(0x3000, 0);
        assert_eq!(p.take(), (vec![(0x1000, 16), (0x2000, 80)], 0));
        assert_eq!(p.take(), (vec![], 0));
    }

    #[test]
    fn the_cap_refuses_long_ranges_and_counts_them() {
        let p = Pending::new(true, 64);
        p.note(0x1000, 64);
        p.note(0x2000, 65);
        p.note(u64::MAX - 4, 8);
        assert_eq!(p.take(), (vec![(0x1000, 64)], 2));
    }

    #[test]
    fn off_notes_nothing() {
        let p = Pending::new(false, 64);
        p.note(0x1000, 16);
        assert_eq!(p.take(), (vec![], 0));
    }

    #[test]
    fn landing_stores_the_gpu_bytes_and_counts() {
        let title = Fake { base: 0x1000, mem: RefCell::new(vec![0xAA; 256]) };
        let gpu = |a: u64, len: u64| (a < 0x2000).then(|| (0..len as u8).collect::<Vec<u8>>());
        let o = land(&[(0x1010, 16), (0x1040, 80), (0x9000, 16)], gpu, |a, d| title.write(a, d));
        assert_eq!((o.copies, o.bytes, o.failed), (2, 96, 1));
        let m = title.mem.borrow();
        assert_eq!(&m[0x10..0x20], &(0..16u8).collect::<Vec<_>>()[..]);
        assert_eq!(m[0x0f], 0xAA);
        assert_eq!(m[0x40 + 79], 79);
        assert_eq!(m[0x40 + 80], 0xAA);
        // The last small range landed is the 80-byte one.
        assert_eq!(o.small, Some(std::array::from_fn(|i| i as u8)));
    }

    #[test]
    fn a_short_store_is_a_failure_and_only_stored_bytes_count() {
        let title = Fake { base: 0x1000, mem: RefCell::new(vec![0; 32]) };
        let o = land(&[(0x1010, 32)], |_, len| Some(vec![7; len as usize]), |a, d| title.write(a, d));
        assert_eq!((o.copies, o.bytes, o.failed, o.small), (0, 16, 1, None));
    }

    #[test]
    fn landing_makes_the_title_hold_the_gpu_bytes() {
        // The copy stage then re-reads these bytes and copies them onto the GPU page: the same bytes.
        let title = Fake { base: 0x1000, mem: RefCell::new(vec![0; 16]) };
        let gpu_page = vec![3u8, 1, 4, 1, 5, 9, 2, 6, 5, 3, 5, 8, 9, 7, 9, 3];
        let o = land(&[(0x1000, 16)], |_, _| Some(gpu_page.clone()), |a, d| title.write(a, d));
        assert_eq!(o.copies, 1);
        let mut back = vec![0u8; 16];
        assert_eq!(title.read(0x1000, &mut back), 16);
        assert_eq!(back, gpu_page);
    }

    #[test]
    fn the_line_names_every_counter() {
        let l = format_line(61, 60, 120, 1920, 1, 2, 1_500_000);
        assert_eq!(l, "tessera-readback: at_present=61 presents=60 readback_copies=120 readback_bytes=1920 readback_failed=1 readback_capped=2 readback_ms=1.50");
        assert_eq!(format_rb([1.0, 0.5, 0.0, 2.25]), "1,0.5,0,2.25");
    }

    #[test]
    fn self_memory_writes_our_own_bytes_and_stops_short_at_unmapped_memory() {
        let mut buf = vec![0u8; 64];
        let at = buf.as_mut_ptr() as u64;
        assert_eq!(crate::world::SelfMemory.write(at + 8, &[1, 2, 3, 4]), 4);
        assert_eq!(&buf[8..12], &[1, 2, 3, 4]);
        assert_eq!(crate::world::SelfMemory.write(0x10, &[1, 2, 3, 4]), 0);
    }
}
