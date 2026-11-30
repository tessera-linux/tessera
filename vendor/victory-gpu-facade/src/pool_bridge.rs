//! The pool bridge: title-memory notices of the HLE turned into pool overlays (docs/research/31 section 3.2 and
//! "Step A"; docs/research/33-pool-bridge.md says what was built and what is not verified).
//!
//! The HLE still makes its sections, views, placeholders and `VirtualFree` calls itself, so Wine owns a view at every
//! address. The bridge OVERLAYS pool pages over those views: after the HLE shows `(section, offset)` at `at`, the bridge
//! maps the pool pages that stand for that part of the section at `at`, in one batch call, and copies the section's
//! current bytes into a pool page the first time that page is overlaid. Before a view is unmapped, split or freed the bridge
//! forgets the overlay (the forget touches no address space, so it is safe before the system call).
//!
//! Off by default: `TESSERA_POOL_XMEM=1` turns it on. With it off every notice costs one relaxed load of [`enabled`].
//!
//! With it on, the copy of a page's bytes into its pool page and the check that follows are plain stores and loads at the title
//! address (`TESSERA_POOL_DIRECT_COPY`, default on; `0` uses `WriteProcessMemory` / `ReadProcessMemory`). Run pool1 measured every
//! such check failing through those calls. A failed check is counted as `copy_write_failed`, `copy_read_failed` or `copy_differs`.
//!
//! Page-list writes (`title_memory_written(.., pages = true)`, which needs `VICTORY_STREAM_NOTICE=0`) land in the section's own
//! mappings, not at the title address (docs/research/34 section 1). Remedy A: when such a write lies over pool pages, the written
//! bytes are copied from a read view of the section, made by the bridge itself with `MapViewOfFile` of the section handle (the HLE
//! passes the handle as the `section` of `title_memory_section`, xmem.rs:680), to the title address, with the same direct store as the
//! seeding copy. The view is mapped on first use and unmapped when the section is closed. `TESSERA_POOL_PAGES_REPAIR=0` turns the
//! copy off and keeps the counting. Remedy C (detection only): when the last view of a seeded page goes, a checksum of the section's
//! bytes of that page is kept; at the next overlay of the page it is compared and a difference is counted in `unshown_section_writes`
//! (a section write made while no view showed the page, for which there is no notice).
//!
//! The notices return nothing. A failed overlay is counted by reason and that range stays on Wine's own view
//! (docs/research/31 section 3.2: "keep individual unsupported ranges on the existing path").
//!
//! The reservation record is `tessera-pool`'s `extents.rs`, included by path: `tessera-pool` links Vulkan (`ash`) and
//! `libc::mmap` and is not a dependency of the Windows-side facade. One source file, no copy.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::Instant;

#[allow(dead_code)]
#[path = "../../../crates/tessera-pool/src/extents.rs"]
mod extents;
use extents::{Extents, State};

/// The pool's page and the HLE's `PAGE` (xmem.rs:385): 64 KiB.
pub const PAGE: u64 = 64 << 10;
/// Bytes checksummed at each end of a page that is overlaid for the first time.
pub const CHECK_BYTES: usize = 64;

/// The code a backend returns for "the real entries are not wired into this build".
pub const NOT_WIRED: u8 = 255;

// ---------------------------------------------------------------------------------------------------------------------
// The backend

/// One run of a batch: `pages` pool pages from `first_page` mapped at consecutive 64 KiB slots from `at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapRun {
    pub at: u64,
    pub first_page: u32,
    pub pages: u32,
}

/// `pages` 64 KiB slots from `at` that no longer show a pool page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForgetRange {
    pub at: u64,
    pub pages: u32,
}

/// Why a backend call failed: 0 is "no reason given", 1 to 7 are `tessera_proto::native::fail` (bad argument, no class, page
/// range, not allocated, outside mirror, mmap, other), [`NOT_WIRED`] is the stub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackendError {
    pub code: u8,
    /// The failure may have replaced views of the title with anonymous memory (a mapping failed half way; the native side cannot
    /// give back the bytes it replaced, docs/research/32-pool-abi.md, `POOL_MAP_BATCH` rule 3).
    pub destructive: bool,
}

impl BackendError {
    pub const fn new(code: u8) -> BackendError {
        BackendError { code, destructive: false }
    }
}

/// The pool's own counters, when the backend can read them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BackendStats {
    pub epoch: u64,
    pub mapped_slots: u64,
    pub map_ns: u64,
    pub forget_ns: u64,
    pub shmem_bytes: u64,
    pub vram_bytes: u64,
}

/// What the bridge needs from the pool. The live build's implementation calls the Wine unix library; the tests' is a fake.
pub trait PoolBackend: Send {
    fn name(&self) -> &'static str;
    /// Maps every run, all or nothing: on `Err` nothing was mapped.
    fn map_batch(&mut self, runs: &[MapRun]) -> Result<(), BackendError>;
    /// The range the pool's sparse mirror covers `(base, span)`, if the backend knows it. The bridge sends a view only when it lies
    /// wholly inside: the native batch cannot be undone once it has replaced a view.
    fn mirror(&self) -> Option<(u64, u64)> {
        None
    }
    /// Forgets the pool's record of the slots; touches no address space.
    fn forget(&mut self, ranges: &[ForgetRange]) -> Result<(), BackendError>;
    /// A run of `pages` contiguous pool pages for a section; the first page.
    fn alloc_run(&mut self, pages: u32) -> Result<u32, BackendError>;
    /// Returns a run. The pool refuses while any of its pages is still mapped.
    fn free_run(&mut self, first_page: u32, pages: u32) -> Result<(), BackendError>;
    fn stats(&mut self) -> Option<BackendStats>;
    /// Reads title memory at `at` without faulting; false if it could not.
    fn read(&mut self, at: u64, out: &mut [u8]) -> bool;
    /// Writes title memory at `at` without faulting; false if it could not.
    fn write(&mut self, at: u64, data: &[u8]) -> bool;
    /// The copy of a page's bytes into the pool page right after the batch that overlaid it. The default is [`write`](Self::write);
    /// the live backend replaces it with a plain store at the title address (`TESSERA_POOL_DIRECT_COPY`).
    fn seed_write(&mut self, at: u64, data: &[u8]) -> bool {
        self.write(at, data)
    }
    /// The read-back of the check after that copy. The default is [`read`](Self::read); the live backend replaces it with a plain load.
    fn seed_read(&mut self, at: u64, out: &mut [u8]) -> bool {
        self.read(at, out)
    }
    /// A read-only view of the whole section (`bytes` long) in this process: its address, or `None`. The default has none.
    fn section_map(&mut self, _section: usize, _bytes: u64) -> Option<u64> {
        None
    }
    /// Unmaps a view made by [`section_map`](Self::section_map).
    fn section_unmap(&mut self, _base: u64) {}
    /// Reads `out.len()` bytes at offset `off` of the section view `base`. The bridge keeps `off + len` inside the section.
    fn section_read(&mut self, _base: u64, _off: u64, _out: &mut [u8]) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Counters

/// Why a range stayed on Wine's view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Why {
    /// The backend is the stub (or the pool was not made).
    NoBackend,
    /// The section was never announced, or its pool pages could not be had.
    UnknownSection,
    /// The reservation record does not hold that range as a placeholder.
    NotPlaceholder,
    /// An address, length or offset that is not a multiple of 64 KiB.
    Unaligned,
    /// The view reaches past the pages of its section.
    BeyondSection,
    /// The bytes of Wine's view could not be read before the overlay.
    SeedRead,
    /// The backend refused for a reason of its own (no code).
    Other,
    BadArgument,
    NoClass,
    PageRange,
    NotAllocated,
    OutsideMirror,
    Mmap,
}

const NWHY: usize = 13;
const WHY_NAMES: [&str; NWHY] = [
    "no_backend",
    "unknown_section",
    "not_placeholder",
    "unaligned",
    "beyond_section",
    "seed_read",
    "other",
    "bad_argument",
    "no_class",
    "page_range",
    "not_allocated",
    "outside_mirror",
    "mmap",
];

impl Why {
    fn of(e: BackendError) -> Why {
        match e.code {
            NOT_WIRED => Why::NoBackend,
            1 => Why::BadArgument,
            2 => Why::NoClass,
            3 => Why::PageRange,
            4 => Why::NotAllocated,
            5 => Why::OutsideMirror,
            6 => Why::Mmap,
            _ => Why::Other,
        }
    }
}

/// The bridge's counters. Plain atomics so the status line reads them without the bridge's lock.
#[derive(Default)]
pub struct Counters {
    /// Notices the bridge looked at (every hooked notice while it is on).
    pub notices: AtomicU64,
    /// Views overlaid / pages in them.
    pub overlays: AtomicU64,
    pub overlay_pages: AtomicU64,
    /// Views left on Wine's view, by [`Why`].
    pub failed: [AtomicU64; NWHY],
    /// `map_batch` calls that succeeded and failed, pages in the successful ones.
    pub batches: AtomicU64,
    pub batches_failed: AtomicU64,
    pub batch_pages: AtomicU64,
    /// Bytes of the views now shown that are pool pages / still Wine's own.
    pub bytes_pool: AtomicU64,
    pub bytes_wine: AtomicU64,
    /// Pages overlaid for the first time (their bytes copied), and the checks made on them.
    pub seeded_pages: AtomicU64,
    pub checks: AtomicU64,
    /// Wine's view changed between the first read and just before the overlay (a title write in the window).
    pub mismatch_race: AtomicU64,
    /// Pages whose check after the overlay failed, by the first cause found: the copy into the pool page failed, else the read-back
    /// failed, else the pool page differs from the checksum taken just before the overlay. Their sum is [`Counters::mismatch_copy`].
    pub copy_write_failed: AtomicU64,
    pub copy_read_failed: AtomicU64,
    pub copy_differs: AtomicU64,
    /// Forget calls, pages forgotten, calls that failed.
    pub forgets: AtomicU64,
    pub forgotten_pages: AtomicU64,
    pub forgets_failed: AtomicU64,
    /// Sections announced, pages in them, sections whose pages could not be had, sections closed.
    pub sections: AtomicU64,
    pub section_pages: AtomicU64,
    pub sections_failed: AtomicU64,
    pub sections_gone: AtomicU64,
    /// Views that were still overlaid when their section was closed.
    pub gone_with_views: AtomicU64,
    /// Notices that did not fit the reservation record (an unknown range).
    pub unknown_unmap: AtomicU64,
    pub unknown_release: AtomicU64,
    pub unknown_commit: AtomicU64,
    pub placeholder_mismatch: AtomicU64,
    /// `VirtualFree` with a size (decommit, or the partial release of a placeholder, which the notice cannot tell apart).
    pub freed_with_size: AtomicU64,
    /// Kernel writes (DirectStorage, `ReadFile`) noticed over a range that shows pool pages (all kinds below).
    pub kernel_writes_on_pool: AtomicU64,
    pub kernel_write_bytes_on_pool: AtomicU64,
    /// `title_memory_written` calls and bytes by kind: `pages` true is a DirectStorage page list (written into the section's own
    /// mappings, which an overlay does not see, docs/research/34 section 1), false is a raw destination. With the default
    /// `VICTORY_STREAM_NOTICE` both reach `kernel_will_write` instead, counted as `kw_calls`.
    pub written_pages_calls: AtomicU64,
    pub written_pages_bytes: AtomicU64,
    pub written_raw_calls: AtomicU64,
    pub written_raw_bytes: AtomicU64,
    pub kw_calls: AtomicU64,
    pub kw_bytes: AtomicU64,
    /// The same, for the part that lies over views that show pool pages.
    pub written_pages_on_pool_calls: AtomicU64,
    pub written_pages_on_pool_bytes: AtomicU64,
    pub written_raw_on_pool_calls: AtomicU64,
    pub written_raw_on_pool_bytes: AtomicU64,
    /// Pages overlaid that were seeded before (nothing copied), and of those the ones whose first and last 64 bytes of Wine's view
    /// were read and compared with the reading of the last overlay; the ones that differed (the section's bytes changed between two
    /// overlays: a DirectStorage page-list write, or a write through a view the overlay did not take); reads that failed.
    pub reoverlay_pages: AtomicU64,
    pub reoverlay_checks: AtomicU64,
    pub section_changed: AtomicU64,
    pub reoverlay_read_failed: AtomicU64,
    /// Pages whose bytes were copied at their first overlay, split by all zero or not.
    pub seeded_zero_pages: AtomicU64,
    pub seeded_nonzero_pages: AtomicU64,
    /// Views refused by the bridge's own prevalidation against the mirror (never sent).
    pub refused_outside_mirror: AtomicU64,
    /// A native batch that failed in a way that may have replaced views with anonymous memory, the pages in it, and of those the
    /// pages the bridge could write back from the bytes it had read.
    pub batches_destructive: AtomicU64,
    pub destroyed_pages: AtomicU64,
    pub restored_pages: AtomicU64,
    /// Remedy A: page-list notices over pool pages from which at least one piece was copied from the section, the bytes copied, and
    /// the notices in which a piece could not be copied (no section view, out of the section, or a failed read or store).
    pub pages_written_copied_calls: AtomicU64,
    pub pages_written_copied_bytes: AtomicU64,
    pub pages_written_copy_failed: AtomicU64,
    /// Remedy C: seeded pages whose section bytes at the next overlay differ from those at their last unshow.
    pub unshown_section_writes: AtomicU64,
}

fn add(c: &AtomicU64, n: u64) {
    c.fetch_add(n, Relaxed);
}

#[allow(deprecated, reason = "fetch_update supports the workspace's Rust 1.88 minimum")]
fn sub_saturating(c: &AtomicU64, n: u64) {
    let _ = c.fetch_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(n)));
}

impl Counters {
    pub fn failed_total(&self) -> u64 {
        self.failed.iter().map(|c| c.load(Relaxed)).sum()
    }

    pub fn failed_by(&self, why: Why) -> u64 {
        self.failed[why as usize].load(Relaxed)
    }

    /// Pages whose check after the copy failed for any reason: the sum of the three `copy_*` counters (the old single counter).
    pub fn mismatch_copy(&self) -> u64 {
        self.copy_write_failed.load(Relaxed) + self.copy_read_failed.load(Relaxed) + self.copy_differs.load(Relaxed)
    }

    pub fn mismatches(&self) -> u64 {
        self.mismatch_race.load(Relaxed) + self.mismatch_copy()
    }
}

/// Nanoseconds in the bridge summed over threads, and on the presenting thread, since the start.
static BRIDGE_NS: AtomicU64 = AtomicU64::new(0);
static BRIDGE_NS_PRESENTING: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------------------------------------------------
// The bridge

/// One view the HLE showed: bytes `offset..offset+len` of `section` at `at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewItem {
    pub at: u64,
    pub len: u64,
    pub section: usize,
    pub offset: u64,
}

struct Section {
    /// The first pool page of the section's run, or why there is none.
    run: Result<u32, Why>,
    pages: u32,
    /// One bit per page: its bytes were copied into the pool page.
    seeded: Vec<u64>,
    /// Checksum of the first and last 64 bytes of Wine's view of each page at the last overlay that read it (0: none).
    sums: Vec<u64>,
    /// The section's size in bytes (the last page may be partial).
    bytes: u64,
    /// The bridge's read view of the section.
    view: SectionView,
    /// Views that show each page now (several for an alias).
    shown: Vec<u16>,
    /// Checksum of the section's bytes of each page at its last unshow (0: none).
    unshown_sums: Vec<u64>,
}

/// State of the read view the bridge makes of a section on first use.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionView {
    Unmapped,
    Mapped(u64),
    /// The mapping failed; it is not tried again.
    Failed,
}

/// Checksum of a page's bytes read from a section view (never 0).
fn page_hash(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for c in bytes.chunks(8) {
        let mut w = [0u8; 8];
        w[..c.len()].copy_from_slice(c);
        h = (h ^ u64::from_le_bytes(w)).wrapping_mul(0x0100_0000_01b3);
        h ^= h >> 32;
    }
    h.max(1)
}

impl Section {
    fn is_seeded(&self, page: u64) -> bool {
        self.seeded.get((page / 64) as usize).is_some_and(|w| w >> (page % 64) & 1 == 1)
    }

    fn set_seeded(&mut self, page: u64) {
        if let Some(w) = self.seeded.get_mut((page / 64) as usize) {
            *w |= 1 << (page % 64);
        }
    }
}

#[derive(Clone, Copy)]
struct View {
    len: u64,
    section: usize,
    /// The page of the section at the view's first byte.
    page0: u64,
    pooled: bool,
}

struct Stash {
    section: usize,
    page: u64,
    at: u64,
    bytes: Vec<u8>,
    first_sum: u64,
}

fn fnv(head: &[u8], tail: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in head.iter().chain(tail) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn page_sum(page: &[u8]) -> u64 {
    fnv(&page[..CHECK_BYTES], &page[page.len() - CHECK_BYTES..])
}

/// The bridge: the reservation record, the (section, index) to pool page table, the views, the backend.
pub struct Bridge {
    be: Box<dyn PoolBackend>,
    mirror: Option<(u64, u64)>,
    extents: Extents,
    sections: HashMap<usize, Section>,
    views: BTreeMap<u64, View>,
    pub counters: Arc<Counters>,
    /// Failed sections whose warn line was written (the first [`SECTION_WARNS`] are).
    section_warns: u32,
    /// Copy page-list writes into overlaid pages (`TESSERA_POOL_PAGES_REPAIR`, default on).
    repair: bool,
    scratch: Vec<u8>,
}

/// Whether `TESSERA_POOL_PAGES_REPAIR` asks for the copy: on unless it is `0`.
fn repair_from(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

/// How many failed sections get a warn line.
const SECTION_WARNS: u32 = 8;

/// The text of the warn line for a section whose pool run could not be had. The pool's free page count is not in
/// [`BackendStats`]; the line gives what the bridge knows: the pages it holds in runs now, and the pool's own counters if any.
fn section_failure_line(section: usize, pages: u32, held_pages: u64, stats: Option<BackendStats>, e: BackendError) -> String {
    let mib = u64::from(pages) * PAGE / (1 << 20);
    let pool = match stats {
        Some(s) => format!("mapped_slots={} shmem_bytes={} vram_bytes={}", s.mapped_slots, s.shmem_bytes, s.vram_bytes),
        None => "stats unavailable".to_string(),
    };
    format!(
        "tessera-pool-bridge: section {section} ({pages} pages, {mib} MiB) got no pool run: backend code {} ({:?}); free pool pages: not reported by the backend; this bridge holds {held_pages} pages in runs; {pool}",
        e.code,
        Why::of(e)
    )
}

impl Bridge {
    pub fn new(be: Box<dyn PoolBackend>) -> Bridge {
        let mirror = be.mirror();
        Bridge { be, mirror, extents: Extents::new(), sections: HashMap::new(), views: BTreeMap::new(), counters: Arc::new(Counters::default()), section_warns: 0, repair: true, scratch: Vec::new() }
    }

    /// Turns the copy of page-list writes on or off; the counting stays.
    pub fn set_repair(&mut self, on: bool) {
        self.repair = on;
    }

    pub fn backend_name(&self) -> &'static str {
        self.be.name()
    }

    /// The pool page that stands for page `index` of `section` (the section's run starts at `first`).
    pub fn pool_page(&self, section: usize, index: u64) -> Option<u32> {
        let s = self.sections.get(&section)?;
        let first = s.run.ok()?;
        (index < u64::from(s.pages)).then(|| first + index as u32)
    }

    fn fail_view(&mut self, it: &ViewItem, why: Why) {
        add(&self.counters.failed[why as usize], 1);
        self.trim_views(it.at, it.at.saturating_add(it.len));
        self.views.insert(it.at, View { len: it.len, section: it.section, page0: it.offset / PAGE, pooled: false });
        add(&self.counters.bytes_wine, it.len);
    }

    /// Removes `[at, end)` from the view records, keeping what lies outside it; returns the bytes removed that were pooled.
    fn trim_views(&mut self, at: u64, end: u64) -> u64 {
        let hit: Vec<u64> = self
            .views
            .range(..end)
            .rev()
            .take_while(|(s, v)| **s + v.len > at)
            .map(|(s, _)| *s)
            .collect();
        let mut pooled = 0;
        for start in hit {
            let Some(v) = self.views.remove(&start) else { continue };
            let vend = start + v.len;
            let (lo, hi) = (start.max(at), vend.min(end));
            if start < at {
                self.views.insert(start, View { len: at - start, ..v });
            }
            if vend > end {
                self.views.insert(end, View { len: vend - end, page0: v.page0 + (end - start) / PAGE, ..v });
            }
            let gone = hi - lo;
            if v.pooled {
                sub_saturating(&self.counters.bytes_pool, gone);
                pooled += gone;
                // Views are 64 KiB aligned, so are the parts a trim removes.
                self.pages_unshown(v.section, v.page0 + (lo - start) / PAGE, gone / PAGE);
            } else {
                sub_saturating(&self.counters.bytes_wine, gone);
            }
        }
        pooled
    }

    /// The read view of `section` (made now if it was not): its address and the section's size.
    fn section_view(&mut self, section: usize) -> Option<(u64, u64)> {
        let s = self.sections.get_mut(&section)?;
        if s.view == SectionView::Unmapped {
            s.view = match self.be.section_map(section, s.bytes) {
                Some(base) => SectionView::Mapped(base),
                None => SectionView::Failed,
            };
        }
        match s.view {
            SectionView::Mapped(base) => Some((base, s.bytes)),
            _ => None,
        }
    }

    /// Checksum of the section's bytes of `page`, read through the section view.
    fn section_page_sum(&mut self, section: usize, page: u64) -> Option<u64> {
        let (base, bytes) = self.section_view(section)?;
        let off = page * PAGE;
        if off >= bytes {
            return None;
        }
        let n = (bytes - off).min(PAGE) as usize;
        let mut buf = std::mem::take(&mut self.scratch);
        buf.resize(n, 0);
        let sum = self.be.section_read(base, off, &mut buf).then(|| page_hash(&buf));
        self.scratch = buf;
        sum
    }

    /// `n` pages from `first` of `section` lost a view. At the last one of a seeded page the section's checksum is kept (remedy C).
    fn pages_unshown(&mut self, section: usize, first: u64, n: u64) {
        for p in first..first + n {
            let Some(s) = self.sections.get_mut(&section) else { return };
            let Some(c) = s.shown.get_mut(p as usize) else { continue };
            *c = c.saturating_sub(1);
            let last = *c == 0 && s.is_seeded(p);
            if last
                && let Some(sum) = self.section_page_sum(section, p)
                && let Some(s) = self.sections.get_mut(&section)
            {
                s.unshown_sums[p as usize] = sum;
            }
        }
    }

    /// `n` pages from `first` of `section` gained a view. At the first one, the checksum kept at the last unshow is compared.
    fn pages_shown(&mut self, section: usize, first: u64, n: u64) {
        for p in first..first + n {
            let Some(s) = self.sections.get_mut(&section) else { return };
            let Some(c) = s.shown.get_mut(p as usize) else { continue };
            *c = c.saturating_add(1);
            if *c != 1 {
                continue;
            }
            let old = std::mem::take(&mut s.unshown_sums[p as usize]);
            if old != 0 && self.section_page_sum(section, p).is_some_and(|sum| sum != old) {
                add(&self.counters.unshown_section_writes, 1);
            }
        }
    }

    /// Remedy A: copies the bytes of a page-list write over `[at, end)` from the section to the title address, for the parts of the
    /// range that lie over views showing pool pages. Unshown parts and parts on Wine's own views are skipped.
    fn copy_written(&mut self, at: u64, end: u64) {
        let pieces: Vec<(u64, u64, usize, u64)> = self
            .views
            .range(..end)
            .rev()
            .take_while(|(s, v)| **s + v.len > at)
            .filter(|(_, v)| v.pooled)
            .map(|(s, v)| {
                let lo = (*s).max(at);
                (lo, (*s + v.len).min(end), v.section, v.page0 * PAGE + (lo - *s))
            })
            .collect();
        let (mut copied, mut failed) = (0u64, false);
        for (lo, hi, section, off) in pieces {
            let Some((base, bytes)) = self.section_view(section) else {
                failed = true;
                continue;
            };
            if off + (hi - lo) > bytes {
                failed = true;
                continue;
            }
            let mut buf = std::mem::take(&mut self.scratch);
            let mut done = 0u64;
            while done < hi - lo {
                let n = (hi - lo - done).min(PAGE) as usize;
                buf.resize(n, 0);
                if !(self.be.section_read(base, off + done, &mut buf) && self.be.seed_write(lo + done, &buf)) {
                    failed = true;
                    break;
                }
                done += n as u64;
            }
            self.scratch = buf;
            copied += done;
        }
        if copied > 0 {
            add(&self.counters.pages_written_copied_calls, 1);
            add(&self.counters.pages_written_copied_bytes, copied);
        }
        if failed {
            add(&self.counters.pages_written_copy_failed, 1);
        }
    }

    fn forget(&mut self, stretches: &[(u64, u64)]) {
        if stretches.is_empty() {
            return;
        }
        let ranges: Vec<ForgetRange> = stretches.iter().map(|&(at, len)| ForgetRange { at, pages: len.div_ceil(PAGE) as u32 }).collect();
        let pages: u64 = ranges.iter().map(|r| u64::from(r.pages)).sum();
        match self.be.forget(&ranges) {
            Ok(()) => {
                add(&self.counters.forgets, 1);
                add(&self.counters.forgotten_pages, pages);
            }
            Err(_) => add(&self.counters.forgets_failed, 1),
        }
    }

    // -- sections ---------------------------------------------------------------------------------------------------

    /// `title_memory_section`: a section of `bytes` came to exist; the pool run for it.
    pub fn section(&mut self, section: usize, bytes: u64) {
        let pages = bytes.div_ceil(PAGE).min(u64::from(u32::MAX)) as u32;
        add(&self.counters.sections, 1);
        add(&self.counters.section_pages, u64::from(pages));
        if self.sections.contains_key(&section) {
            // A handle value came back without its close being noticed: the old run is given up.
            self.section_gone(section);
        }
        let run = match self.be.alloc_run(pages) {
            Ok(first) => Ok(first),
            Err(e) => {
                add(&self.counters.sections_failed, 1);
                if self.section_warns < SECTION_WARNS {
                    self.section_warns += 1;
                    let held: u64 = self.sections.values().filter(|s| s.run.is_ok()).map(|s| u64::from(s.pages)).sum();
                    let stats = self.be.stats();
                    tracing::warn!("{}", section_failure_line(section, pages, held, stats, e));
                }
                Err(match Why::of(e) {
                    Why::NoBackend => Why::NoBackend,
                    _ => Why::UnknownSection,
                })
            }
        };
        self.sections.insert(
            section,
            Section {
                run,
                pages,
                seeded: vec![0; (pages as usize).div_ceil(64)],
                sums: vec![0; pages as usize],
                bytes,
                view: SectionView::Unmapped,
                shown: vec![0; pages as usize],
                unshown_sums: vec![0; pages as usize],
            },
        );
    }

    /// `title_memory_section_gone`: the section was closed. Views of it that are still overlaid are forgotten first; then its run
    /// goes back to the pool.
    pub fn section_gone(&mut self, section: usize) {
        add(&self.counters.sections_gone, 1);
        let Some(s) = self.sections.remove(&section) else { return };
        let mine: Vec<(u64, u64)> = self.views.iter().filter(|(_, v)| v.pooled && v.section == section).map(|(a, v)| (*a, v.len)).collect();
        if !mine.is_empty() {
            add(&self.counters.gone_with_views, mine.len() as u64);
            let mut stretches = Vec::new();
            for (at, len) in &mine {
                if let Ok(mut st) = self.extents.unshow(*at, *len) {
                    stretches.append(&mut st);
                }
                self.trim_views(*at, at + len);
            }
            self.forget(&stretches);
        }
        if let Ok(first) = s.run {
            // The pool refuses while a page is still mapped; a refusal leaves the run allocated (counted as a failed forget-free).
            if self.be.free_run(first, s.pages).is_err() {
                add(&self.counters.forgets_failed, 1);
            }
        }
        if let SectionView::Mapped(base) = s.view {
            self.be.section_unmap(base);
        }
    }

    // -- reservations -----------------------------------------------------------------------------------------------

    /// `title_memory_allocated`: a reservation came to exist, or committed memory was made over one.
    pub fn allocated(&mut self, at: u64, len: u64) {
        if self.extents.state_at(at).is_some() {
            if self.extents.commit(at, len).is_err() {
                add(&self.counters.unknown_commit, 1);
            }
        } else if self.extents.reserve(at, len, State::Committed).is_err() {
            add(&self.counters.unknown_commit, 1);
        }
    }

    /// `title_memory_placeholder`: a range became a placeholder (a new reservation, or a view was unmapped).
    pub fn placeholder(&mut self, at: u64, len: u64) {
        match self.extents.state_at(at) {
            None => {
                if self.extents.reserve(at, len, State::Placeholder).is_err() {
                    add(&self.counters.placeholder_mismatch, 1);
                }
            }
            Some(State::Placeholder) => {}
            Some(_) if self.extents.extent_of(at) == Some(len) => {
                // `allocated` recorded the reservation a moment ago; the host made it a placeholder.
                let views = self.extents.release(at, 0).unwrap_or_default();
                self.forget(&views);
                let _ = self.extents.reserve(at, len, State::Placeholder);
            }
            Some(_) => add(&self.counters.placeholder_mismatch, 1),
        }
    }

    /// `title_memory_freed`: `VirtualFree(at, len)`. Length 0 is the release of the whole reservation; a length is a decommit (or
    /// the partial release of a placeholder; the notice does not carry the call's kind).
    pub fn freed(&mut self, at: u64, len: u64) {
        if len == 0 {
            let extent = self.extents.extent_of(at);
            match self.extents.release(at, 0) {
                Ok(views) => {
                    self.forget(&views);
                    self.trim_views(at, at + extent.unwrap_or(0));
                }
                Err(_) => add(&self.counters.unknown_release, 1),
            }
        } else {
            add(&self.counters.freed_with_size, 1);
            match self.extents.decommit(at, len) {
                Ok(views) => {
                    self.forget(&views);
                    self.trim_views(at, at + len);
                }
                Err(_) => add(&self.counters.unknown_release, 1),
            }
        }
    }

    /// `title_memory_unmapping`: the HLE is about to unmap `[at, at + len)` (a split is announced first, then this call for the
    /// whole view). The overlay is forgotten before the system call.
    pub fn unmapping(&mut self, at: u64, len: u64) {
        match self.extents.unshow(at, len) {
            Ok(views) => self.forget(&views),
            Err(_) => add(&self.counters.unknown_unmap, 1),
        }
        self.trim_views(at, at + len);
    }

    // -- views ------------------------------------------------------------------------------------------------------

    /// Everything the native batch checks before its first mapping, checked here against the bridge's own tables, so that a batch the
    /// native side refuses is not expected (a refusal after `MAP_FIXED` began cannot give back the replaced views).
    fn check_item(&self, it: &ViewItem) -> Result<u32, Why> {
        if it.len == 0 || it.at == 0 || !it.at.is_multiple_of(PAGE) || !it.len.is_multiple_of(PAGE) || !it.offset.is_multiple_of(PAGE) {
            return Err(Why::Unaligned);
        }
        // The native side takes slots below 2^31.
        if (it.at + it.len) / PAGE >= 1 << 31 {
            return Err(Why::BadArgument);
        }
        if let Some((base, span)) = self.mirror
            && !(it.at >= base && it.at + it.len <= base.saturating_add(span))
        {
            add(&self.counters.refused_outside_mirror, 1);
            return Err(Why::OutsideMirror);
        }
        let s = self.sections.get(&it.section).ok_or(Why::UnknownSection)?;
        let first = s.run?;
        let page0 = it.offset / PAGE;
        if page0 + it.len / PAGE > u64::from(s.pages) {
            return Err(Why::BeyondSection);
        }
        Ok(first + page0 as u32)
    }

    /// `title_memory_view` for one or more views the HLE showed (several when a mapping change was batched): overlays them in
    /// one backend call. A view that cannot be overlaid stays on Wine's view and is counted.
    pub fn views(&mut self, items: &[ViewItem]) {
        let mut shown: Vec<(ViewItem, u32)> = Vec::new();
        let mut stash: Vec<Stash> = Vec::new();
        // (section, page) -> checksum of Wine's view now, for pages that were seeded before.
        let mut resums: Vec<(usize, u64, u64)> = Vec::new();
        let mut stashed: HashSet<(usize, u64)> = HashSet::new();
        let mut again = 0u64;
        for it in items {
            let first = match self.check_item(it) {
                Ok(f) => f,
                Err(why) => {
                    self.fail_view(it, why);
                    continue;
                }
            };
            if self.extents.show(it.at, it.len).is_err() {
                self.fail_view(it, Why::NotPlaceholder);
                continue;
            }
            // The first time a page of a section is overlaid its current bytes are read from Wine's view (still there). A page
            // that was overlaid before is not copied; the two ends of Wine's view of it are read and compared with the last reading.
            let stash_before = stash.len();
            let resums_before = resums.len();
            let mut added: Vec<(usize, u64)> = Vec::new();
            let mut read_ok = true;
            for k in 0..it.len / PAGE {
                let sp = it.offset / PAGE + k;
                if stashed.contains(&(it.section, sp)) {
                    continue;
                }
                let at = it.at + k * PAGE;
                let seeded = self.sections.get(&it.section).is_some_and(|s| s.is_seeded(sp));
                if seeded {
                    again += 1;
                    let (mut head, mut tail) = ([0u8; CHECK_BYTES], [0u8; CHECK_BYTES]);
                    if self.be.read(at, &mut head) && self.be.read(at + PAGE - CHECK_BYTES as u64, &mut tail) {
                        stashed.insert((it.section, sp));
                        added.push((it.section, sp));
                        resums.push((it.section, sp, fnv(&head, &tail)));
                    } else {
                        add(&self.counters.reoverlay_read_failed, 1);
                    }
                    continue;
                }
                let mut bytes = vec![0u8; PAGE as usize];
                if !self.be.read(at, &mut bytes) {
                    read_ok = false;
                    break;
                }
                let first_sum = page_sum(&bytes);
                stashed.insert((it.section, sp));
                added.push((it.section, sp));
                stash.push(Stash { section: it.section, page: sp, at, bytes, first_sum });
            }
            if !read_ok {
                stash.truncate(stash_before);
                resums.truncate(resums_before);
                for key in added {
                    stashed.remove(&key);
                }
                let _ = self.extents.unshow(it.at, it.len);
                self.fail_view(it, Why::SeedRead);
                continue;
            }
            shown.push((*it, first));
        }
        if shown.is_empty() {
            return;
        }
        // Just before the overlay: the bytes at both ends of every page to be copied, once more. A difference means a thread wrote
        // to the page while it was being read.
        let mut pre: Vec<u64> = Vec::with_capacity(stash.len());
        for s in &stash {
            let (mut head, mut tail) = ([0u8; CHECK_BYTES], [0u8; CHECK_BYTES]);
            let ok = self.be.read(s.at, &mut head) && self.be.read(s.at + PAGE - CHECK_BYTES as u64, &mut tail);
            let sum = if ok { fnv(&head, &tail) } else { !s.first_sum };
            if sum != s.first_sum {
                add(&self.counters.mismatch_race, 1);
            }
            pre.push(sum);
        }
        let runs: Vec<MapRun> = shown.iter().map(|(it, first)| MapRun { at: it.at, first_page: *first, pages: (it.len / PAGE) as u32 }).collect();
        if let Err(e) = self.be.map_batch(&runs) {
            add(&self.counters.batches_failed, 1);
            let why = Why::of(e);
            if e.destructive {
                // The views of this batch may now be anonymous memory. The pages whose bytes were read are written back; the others
                // (pages overlaid before) cannot be, and the title will see zeros there.
                add(&self.counters.batches_destructive, 1);
                let pages: u64 = runs.iter().map(|r| u64::from(r.pages)).sum();
                add(&self.counters.destroyed_pages, pages);
                let mut restored = 0;
                for s in &stash {
                    if self.be.write(s.at, &s.bytes) {
                        restored += 1;
                    }
                }
                add(&self.counters.restored_pages, restored);
                tracing::warn!("tessera-pool-bridge: a native batch of {pages} pages failed after it began ({why:?}); {restored} first-time pages were written back");
            }
            for (it, _) in &shown {
                let _ = self.extents.unshow(it.at, it.len);
                self.fail_view(it, why);
            }
            return;
        }
        add(&self.counters.batches, 1);
        add(&self.counters.batch_pages, runs.iter().map(|r| u64::from(r.pages)).sum());
        // The copy into the pool pages, and the check: first and last bytes of the pool page against the checksum from before.
        for (s, before) in stash.iter().zip(&pre) {
            add(&self.counters.seeded_pages, 1);
            add(&self.counters.checks, 1);
            if s.bytes.iter().all(|&b| b == 0) {
                add(&self.counters.seeded_zero_pages, 1);
            } else {
                add(&self.counters.seeded_nonzero_pages, 1);
            }
            let wrote = self.be.seed_write(s.at, &s.bytes);
            let (mut head, mut tail) = ([0u8; CHECK_BYTES], [0u8; CHECK_BYTES]);
            let read = self.be.seed_read(s.at, &mut head) && self.be.seed_read(s.at + PAGE - CHECK_BYTES as u64, &mut tail);
            // One cause per page, the first found, so the three counters add up to the pages whose check failed.
            if !wrote {
                add(&self.counters.copy_write_failed, 1);
            } else if !read {
                add(&self.counters.copy_read_failed, 1);
            } else if fnv(&head, &tail) != *before {
                add(&self.counters.copy_differs, 1);
            }
            if let Some(sec) = self.sections.get_mut(&s.section) {
                sec.set_seeded(s.page);
                sec.sums[s.page as usize] = *before;
            }
        }
        add(&self.counters.reoverlay_pages, again);
        for &(section, page, sum) in &resums {
            add(&self.counters.reoverlay_checks, 1);
            if let Some(sec) = self.sections.get_mut(&section) {
                let old = std::mem::replace(&mut sec.sums[page as usize], sum);
                if old != 0 && old != sum {
                    add(&self.counters.section_changed, 1);
                }
            }
        }
        for (it, _) in &shown {
            self.trim_views(it.at, it.at + it.len);
            self.views.insert(it.at, View { len: it.len, section: it.section, page0: it.offset / PAGE, pooled: true });
            self.pages_shown(it.section, it.offset / PAGE, it.len / PAGE);
            add(&self.counters.bytes_pool, it.len);
            add(&self.counters.overlays, 1);
            add(&self.counters.overlay_pages, it.len / PAGE);
        }
    }

    /// A kernel write into `[at, at + len)` was noticed: `Some(true)` is `title_memory_written(.., pages = true)` (a DirectStorage page
    /// list), `Some(false)` the raw form, `None` is `kernel_will_write` (the default `VICTORY_STREAM_NOTICE`, both kinds).
    /// Counted by kind, and again when the range shows pool pages: bytes a page-list write put in the section's own mappings
    /// (xmem.rs:408-446) do not reach an overlay.
    pub fn kernel_write(&mut self, at: u64, len: u64, pages: Option<bool>) {
        let c = &self.counters;
        match pages {
            Some(true) => {
                add(&c.written_pages_calls, 1);
                add(&c.written_pages_bytes, len);
            }
            Some(false) => {
                add(&c.written_raw_calls, 1);
                add(&c.written_raw_bytes, len);
            }
            None => {
                add(&c.kw_calls, 1);
                add(&c.kw_bytes, len);
            }
        }
        let end = at.saturating_add(len);
        let hit = self.views.range(..end).rev().take_while(|(s, v)| **s + v.len > at).any(|(_, v)| v.pooled);
        if hit {
            let c = &self.counters;
            add(&c.kernel_writes_on_pool, 1);
            add(&c.kernel_write_bytes_on_pool, len);
            match pages {
                Some(true) => {
                    add(&c.written_pages_on_pool_calls, 1);
                    add(&c.written_pages_on_pool_bytes, len);
                }
                Some(false) => {
                    add(&c.written_raw_on_pool_calls, 1);
                    add(&c.written_raw_on_pool_bytes, len);
                }
                None => {}
            }
            if pages == Some(true) && self.repair {
                self.copy_written(at, end);
            }
        }
    }

    // -- test and report helpers ------------------------------------------------------------------------------------

    /// What the reservation record holds at `address`.
    pub fn state_at(&self, address: u64) -> Option<State> {
        self.extents.state_at(address)
    }

    /// The view records as (address, length, pooled).
    pub fn view_records(&self) -> Vec<(u64, u64, bool)> {
        self.views.iter().map(|(a, v)| (*a, v.len, v.pooled)).collect()
    }

    pub fn is_seeded(&self, section: usize, index: u64) -> bool {
        self.sections.get(&section).is_some_and(|s| s.is_seeded(index))
    }

    pub fn backend_stats(&mut self) -> Option<BackendStats> {
        self.be.stats()
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The stub backend

/// The backend of a build in which the pool's unix entries are not wired: every call fails with [`NOT_WIRED`], so every
/// section and view is counted under `no_backend` and stays on Wine's views.
pub struct NotWired;

impl PoolBackend for NotWired {
    fn name(&self) -> &'static str {
        "not wired"
    }
    fn map_batch(&mut self, _: &[MapRun]) -> Result<(), BackendError> {
        Err(BackendError::new(NOT_WIRED))
    }
    fn forget(&mut self, _: &[ForgetRange]) -> Result<(), BackendError> {
        Err(BackendError::new(NOT_WIRED))
    }
    fn alloc_run(&mut self, _: u32) -> Result<u32, BackendError> {
        Err(BackendError::new(NOT_WIRED))
    }
    fn free_run(&mut self, _: u32, _: u32) -> Result<(), BackendError> {
        Err(BackendError::new(NOT_WIRED))
    }
    fn stats(&mut self) -> Option<BackendStats> {
        None
    }
    fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
        false
    }
    fn write(&mut self, _: u64, _: &[u8]) -> bool {
        false
    }
}

/// The backend that calls the pool's unix entries (docs/research/32-pool-abi.md) through `tessera_shim::pool_link`.
pub struct LinkBackend {
    link: tessera_shim::pool_link::PoolLink,
    mirror: Option<(u64, u64)>,
    /// Seed and check with plain stores and loads at the title address instead of `WriteProcessMemory` / `ReadProcessMemory`.
    #[cfg_attr(not(windows), allow(dead_code))]
    direct_copy: bool,
}

/// Whether `TESSERA_POOL_DIRECT_COPY` asks for the direct copy: on unless it is `0`.
fn direct_copy_from(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

impl LinkBackend {
    /// The direct copy follows `TESSERA_POOL_DIRECT_COPY` (default on).
    pub fn new(link: tessera_shim::pool_link::PoolLink, mirror: Option<(u64, u64)>) -> LinkBackend {
        let direct_copy = direct_copy_from(std::env::var("TESSERA_POOL_DIRECT_COPY").ok().as_deref());
        LinkBackend { link, mirror, direct_copy }
    }
}

fn code(f: tessera_shim::pool_link::Failure) -> BackendError {
    use tessera_proto::native::status;
    // `MAP_FAILED` and `ROLLBACK_FAILED` come after the native side began to replace views.
    BackendError { code: u8::try_from(f.reason).unwrap_or(0), destructive: matches!(f.status, status::MAP_FAILED | status::ROLLBACK_FAILED) }
}

impl PoolBackend for LinkBackend {
    fn name(&self) -> &'static str {
        "unix library"
    }
    fn mirror(&self) -> Option<(u64, u64)> {
        self.mirror
    }
    fn map_batch(&mut self, runs: &[MapRun]) -> Result<(), BackendError> {
        let v: Vec<(u64, u32, u32)> = runs.iter().map(|r| (r.at, r.first_page, r.pages)).collect();
        self.link.map_batch(&v).map_err(code)
    }
    fn forget(&mut self, ranges: &[ForgetRange]) -> Result<(), BackendError> {
        let v: Vec<(u64, u32)> = ranges.iter().map(|r| (r.at, r.pages)).collect();
        self.link.forget(&v).map_err(code)
    }
    fn alloc_run(&mut self, pages: u32) -> Result<u32, BackendError> {
        self.link.alloc(pages).map_err(code)
    }
    fn free_run(&mut self, first_page: u32, pages: u32) -> Result<(), BackendError> {
        self.link.free(first_page, pages).map_err(code)
    }
    fn stats(&mut self) -> Option<BackendStats> {
        let s = self.link.stats()?;
        Some(BackendStats { epoch: s.epoch, mapped_slots: s.mapped_slots, map_ns: s.map_ns, forget_ns: s.forget_ns, shmem_bytes: s.shmem_bytes, vram_bytes: s.vram_bytes })
    }
    #[cfg(windows)]
    fn read(&mut self, at: u64, out: &mut [u8]) -> bool {
        title_read(at, out)
    }
    #[cfg(windows)]
    fn write(&mut self, at: u64, data: &[u8]) -> bool {
        title_write(at, data)
    }
    #[cfg(windows)]
    fn seed_write(&mut self, at: u64, data: &[u8]) -> bool {
        if self.direct_copy { title_store(at, data) } else { title_write(at, data) }
    }
    #[cfg(windows)]
    fn seed_read(&mut self, at: u64, out: &mut [u8]) -> bool {
        if self.direct_copy { title_load(at, out) } else { title_read(at, out) }
    }
    #[cfg(windows)]
    fn section_map(&mut self, section: usize, _bytes: u64) -> Option<u64> {
        section_view_map(section)
    }
    #[cfg(windows)]
    fn section_unmap(&mut self, base: u64) {
        section_view_unmap(base);
    }
    #[cfg(windows)]
    fn section_read(&mut self, base: u64, off: u64, out: &mut [u8]) -> bool {
        title_load(base + off, out)
    }
    #[cfg(not(windows))]
    fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
        false
    }
    #[cfg(not(windows))]
    fn write(&mut self, _: u64, _: &[u8]) -> bool {
        false
    }
}

#[cfg(any(windows, test))]
const OVERLAY_RANGE: (u64, u64) = (0x1_0000_0000, 1 << 40);

#[cfg(any(windows, test))]
fn pool_plan(s_bytes: u64, live_flags: Option<u32>, title_override: Option<&str>) -> Result<tessera_shim::pool_link::PoolPlan, String> {
    use tessera_proto::native::{CREATE_SHARED_RENDERER_DEVICE, CREATE_SURFACE, LIVE_WINDOW};
    use tessera_shim::unix::{LIVE_MIRROR_RANGE, title_range};

    let (mut mirror_base, mut mirror_span) = OVERLAY_RANGE;
    let mut flags = CREATE_SHARED_RENDERER_DEVICE;
    if let Some(live_flags) = live_flags {
        if live_flags & LIVE_WINDOW != 0 {
            flags |= CREATE_SURFACE;
        }
        // Cover the live range before any overlays or reservations, keeping the bridge's overlay aperture.
        let (base, span) = LIVE_MIRROR_RANGE;
        let ((title_base, title_span), _) = title_range(0, title_override);
        let title_end = title_span.div_ceil(PAGE).checked_mul(PAGE)
            .and_then(|span| title_base.checked_add(span))
            .ok_or("TESSERA_TITLE_RANGE overflows the shared mirror address range")?;
        let end = (mirror_base + mirror_span).max(base + span).max(title_end);
        mirror_base = base;
        mirror_span = end - base;
    }
    Ok(tessera_shim::pool_link::PoolPlan { s_bytes, mirror_base, mirror_span, flags })
}

/// The pool uses `TESSERA_POOL_S_GIB` GiB of class S on the renderer's device. Without a size the stub keeps views on Wine.
fn real_backend() -> Box<dyn PoolBackend> {
    #[cfg(windows)]
    {
        use tessera_shim::pool_link::{PoolLink, load};
        let Some(gib) = std::env::var("TESSERA_POOL_S_GIB").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|g| *g > 0) else {
            tracing::warn!("tessera-pool-bridge: TESSERA_POOL_S_GIB is not set (the pool's size is not decided); backend not wired, every range stays on Wine's views");
            return Box::new(NotWired);
        };
        let live = std::env::var("TESSERA_BACKEND").is_ok_and(|v| v.trim() == "native");
        let live_flags = live.then(|| tessera_shim::device::window_mode().live_flags());
        let title_override = std::env::var("TESSERA_TITLE_RANGE").ok();
        let plan = match pool_plan(gib << 30, live_flags, title_override.as_deref()) {
            Ok(plan) => plan,
            Err(e) => {
                tracing::warn!("tessera-pool-bridge: {e}; backend not wired");
                return Box::new(NotWired);
            }
        };
        let live_path = live.then(|| std::env::var("TESSERA_NATIVE_SO").ok()).flatten();
        let path = std::env::var("TESSERA_POOL_NATIVE").ok().or(live_path);
        let mut link = match load(path.as_deref()) {
            Ok(call) => PoolLink::new(call),
            Err(e) => {
                tracing::warn!("tessera-pool-bridge: cannot load the unix library: {e}; backend not wired");
                return Box::new(NotWired);
            }
        };
        match link.create(&plan) {
            Ok(()) => {
                tracing::info!("tessera-pool-bridge: pool made: {gib} GiB class S, mirror {:#x} + {:#x}, unix library {}", plan.mirror_base, plan.mirror_span, path.as_deref().unwrap_or("beside the executable"));
                if live {
                    let _ = LIVE_POOL.set(link.clone());
                }
                Box::new(LinkBackend::new(link, Some(OVERLAY_RANGE)))
            }
            Err(e) => {
                tracing::warn!("tessera-pool-bridge: pool not made: {e}; backend not wired");
                Box::new(NotWired)
            }
        }
    }
    #[cfg(not(windows))]
    {
        Box::new(NotWired)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The global bridge and the notice entry points

/// 0 not decided, 1 off, 2 on.
static MODE: AtomicU8 = AtomicU8::new(0);
static BRIDGE: Mutex<Option<Bridge>> = Mutex::new(None);
static COUNTERS: OnceLock<Arc<Counters>> = OnceLock::new();
#[cfg(windows)]
static LIVE_POOL: OnceLock<tessera_shim::pool_link::PoolLink> = OnceLock::new();

/// Connect through the bridge's dispatcher when it made a pool for the live renderer.
#[cfg(windows)]
pub(crate) fn connect_live(base: u64, span: u64, flags: u32) -> Option<Result<tessera_shim::unix::UnixLibrary, String>> {
    // Wait for the one-time initialization that publishes the shared dispatcher.
    if !decide() {
        return None;
    }
    LIVE_POOL.get().map(|link| link.connect_live(base, span, flags))
}

/// Whether the bridge is on (`TESSERA_POOL_XMEM=1`). One relaxed load once it is decided.
#[inline]
pub fn enabled() -> bool {
    match MODE.load(Relaxed) {
        2 => true,
        1 => false,
        _ => decide(),
    }
}

#[cold]
fn decide() -> bool {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let on = std::env::var("TESSERA_POOL_XMEM").is_ok_and(|v| v == "1");
        if on {
            let mut b = Bridge::new(real_backend());
            b.set_repair(repair_from(std::env::var("TESSERA_POOL_PAGES_REPAIR").ok().as_deref()));
            install(b);
        }
        MODE.store(if on { 2 } else { 1 }, Relaxed);
    });
    MODE.load(Relaxed) == 2
}

fn install(b: Bridge) {
    tracing::info!("tessera-pool-bridge: on (TESSERA_POOL_XMEM=1), backend: {}", b.backend_name());
    let _ = COUNTERS.set(b.counters.clone());
    tessera_shim::hooks::set_pool_status(status_text);
    *BRIDGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(b);
}

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static PENDING: RefCell<Vec<ViewItem>> = const { RefCell::new(Vec::new()) };
}

/// Times a handler: the ledger's "pool bridge" category and the totals of the status line.
struct Timed {
    _scope: tessera_shim::hooks::BridgeTimer,
    start: Instant,
}

impl Timed {
    fn start() -> Timed {
        Timed { _scope: tessera_shim::hooks::bridge_timer(), start: Instant::now() }
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        let ns = self.start.elapsed().as_nanos() as u64;
        BRIDGE_NS.fetch_add(ns, Relaxed);
        if tessera_shim::ledger::on_presenter() {
            BRIDGE_NS_PRESENTING.fetch_add(ns, Relaxed);
        }
    }
}

/// Runs `f` on the bridge after applying the views this thread has queued.
fn with(f: impl FnOnce(&mut Bridge)) {
    let _t = Timed::start();
    let queued = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    let mut g = BRIDGE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(b) = g.as_mut() else { return };
    add(&b.counters.notices, 1);
    if !queued.is_empty() {
        b.views(&queued);
    }
    f(b);
}

pub fn n_allocated(at: usize, len: usize) {
    with(|b| b.allocated(at as u64, len as u64));
}
pub fn n_placeholder(at: usize, len: usize) {
    with(|b| b.placeholder(at as u64, len as u64));
}
pub fn n_freed(at: usize, len: usize) {
    with(|b| b.freed(at as u64, len as u64));
}
pub fn n_unmapping(at: usize, len: usize) {
    with(|b| b.unmapping(at as u64, len as u64));
}
pub fn n_section(section: usize, bytes: u64) {
    with(|b| b.section(section, bytes));
}
pub fn n_section_gone(section: usize) {
    with(|b| b.section_gone(section));
}
/// A notice the bridge only counts (splitting, remapped, replacing a placeholder, view shown).
pub fn n_counted() {
    with(|_| {});
}
pub fn n_kernel_write(at: usize, len: usize, pages: Option<bool>) {
    with(|b| b.kernel_write(at as u64, len as u64, pages));
}

/// `title_memory_view`: queued while this thread holds a mapping change (`title_memory_remapping`), applied as one batch when it ends;
/// applied at once otherwise.
pub fn n_view(at: usize, len: usize, section: usize, offset: u64) {
    let item = ViewItem { at: at as u64, len: len as u64, section, offset };
    if DEPTH.with(|d| d.get()) > 0 {
        let _t = Timed::start();
        PENDING.with(|p| p.borrow_mut().push(item));
        if let Some(c) = COUNTERS.get() {
            add(&c.notices, 1);
        }
    } else {
        with(|b| b.views(&[item]));
    }
}

/// A mapping change begins on this thread.
pub fn begin_change() {
    DEPTH.with(|d| d.set(d.get() + 1));
}

/// A mapping change ended on this thread; the views it queued are overlaid in one batch.
pub fn end_change() {
    let depth = DEPTH.with(|d| {
        let v = d.get().saturating_sub(1);
        d.set(v);
        v
    });
    if depth == 0 && PENDING.with(|p| !p.borrow().is_empty()) {
        with(|_| {});
    }
}

/// The counters as `key=value` pairs for the periodic presents line, each led by a space.
fn status_text() -> String {
    use std::fmt::Write as _;
    let Some(c) = COUNTERS.get() else { return String::new() };
    let g = |a: &AtomicU64| a.load(Relaxed);
    let wired = BRIDGE.lock().map(|b| b.as_ref().is_some_and(|b| b.backend_name() != "not wired")).unwrap_or(false);
    let repair_on = BRIDGE.lock().map(|b| b.as_ref().is_some_and(|b| b.repair)).unwrap_or(false);
    let mut s = format!(
        " pool_xmem=1 pool_wired={} pool_notices={} pool_overlays={} pool_overlay_pages={} pool_overlays_failed={}",
        u8::from(wired),
        g(&c.notices),
        g(&c.overlays),
        g(&c.overlay_pages),
        c.failed_total()
    );
    for (i, name) in WHY_NAMES.iter().enumerate() {
        let n = g(&c.failed[i]);
        if n > 0 {
            let _ = write!(s, " pool_failed:{name}={n}");
        }
    }
    let _ = write!(
        s,
        " pool_bytes_on_wine={} pool_bytes_on_pool={} pool_batches={} pool_batches_failed={} pool_seeded_pages={} pool_checks={} pool_mismatch_race={} pool_mismatch_copy={} pool_copy_write_failed={} pool_copy_read_failed={} pool_copy_differs={} pool_forgets={} pool_forgotten_pages={} pool_forgets_failed={} pool_sections={} pool_sections_failed={} pool_unknown={} pool_kernel_writes_on_pool={} pool_written_pages_calls={} pool_written_pages_bytes={} pool_written_raw_calls={} pool_written_raw_bytes={} pool_kw_calls={} pool_kw_bytes={} pool_written_pages_on_pool_calls={} pool_written_pages_on_pool_bytes={} pool_written_raw_on_pool_calls={} pool_written_raw_on_pool_bytes={} pool_reoverlay_pages={} pool_reoverlay_checks={} pool_section_changed={} pool_reoverlay_read_failed={} pool_seeded_zero_pages={} pool_seeded_nonzero_pages={} pool_refused_outside_mirror={} pool_batches_destructive={} pool_destroyed_pages={} pool_restored_pages={} pool_pages_repair={} pool_pages_written_copied_calls={} pool_pages_written_copied_bytes={} pool_pages_written_copy_failed={} pool_unshown_section_writes={} pool_bridge_ms={:.1} pool_bridge_ms_presenting={:.1}",
        g(&c.bytes_wine),
        g(&c.bytes_pool),
        g(&c.batches),
        g(&c.batches_failed),
        g(&c.seeded_pages),
        g(&c.checks),
        g(&c.mismatch_race),
        c.mismatch_copy(),
        g(&c.copy_write_failed),
        g(&c.copy_read_failed),
        g(&c.copy_differs),
        g(&c.forgets),
        g(&c.forgotten_pages),
        g(&c.forgets_failed),
        g(&c.sections),
        g(&c.sections_failed),
        g(&c.unknown_unmap) + g(&c.unknown_release) + g(&c.unknown_commit) + g(&c.placeholder_mismatch),
        g(&c.kernel_writes_on_pool),
        g(&c.written_pages_calls),
        g(&c.written_pages_bytes),
        g(&c.written_raw_calls),
        g(&c.written_raw_bytes),
        g(&c.kw_calls),
        g(&c.kw_bytes),
        g(&c.written_pages_on_pool_calls),
        g(&c.written_pages_on_pool_bytes),
        g(&c.written_raw_on_pool_calls),
        g(&c.written_raw_on_pool_bytes),
        g(&c.reoverlay_pages),
        g(&c.reoverlay_checks),
        g(&c.section_changed),
        g(&c.reoverlay_read_failed),
        g(&c.seeded_zero_pages),
        g(&c.seeded_nonzero_pages),
        g(&c.refused_outside_mirror),
        g(&c.batches_destructive),
        g(&c.destroyed_pages),
        g(&c.restored_pages),
        u8::from(repair_on),
        g(&c.pages_written_copied_calls),
        g(&c.pages_written_copied_bytes),
        g(&c.pages_written_copy_failed),
        g(&c.unshown_section_writes),
        BRIDGE_NS.load(Relaxed) as f64 / 1e6,
        BRIDGE_NS_PRESENTING.load(Relaxed) as f64 / 1e6
    );
    s
}

// ---------------------------------------------------------------------------------------------------------------------
// Memory access of the live build

/// Reads title memory with `ReadProcessMemory`, which answers false instead of faulting.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn title_read(at: u64, out: &mut [u8]) -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn ReadProcessMemory(p: *mut std::ffi::c_void, from: *const std::ffi::c_void, to: *mut std::ffi::c_void, n: usize, done: *mut usize) -> i32;
    }
    let mut done = 0usize;
    // SAFETY: a read of this process into a buffer of the stated size.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, out.as_mut_ptr().cast(), out.len(), &mut done) };
    ok != 0 && done == out.len()
}

/// Writes title memory with `WriteProcessMemory`, which answers false instead of faulting.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn title_write(at: u64, data: &[u8]) -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn WriteProcessMemory(p: *mut std::ffi::c_void, to: *mut std::ffi::c_void, from: *const std::ffi::c_void, n: usize, done: *mut usize) -> i32;
    }
    let mut done = 0usize;
    // SAFETY: a write of this process from a buffer of the stated size.
    let ok = unsafe { WriteProcessMemory(GetCurrentProcess(), at as *mut _, data.as_ptr().cast(), data.len(), &mut done) };
    ok != 0 && done == data.len()
}

/// Copies `data` to the title address `at` with a plain store (no system call). Used only on a page the batch before it just
/// overlaid, on the same thread, so the page is mapped and writable and the store cannot fault.
// shortcut: no check that `at` is still mapped. A view mapped read-only, or a view another thread unmapped between the batch and
// this call, would raise an access violation in the title's process instead of a false return.
#[cfg(windows)]
pub(crate) fn title_store(at: u64, data: &[u8]) -> bool {
    // SAFETY: see above; `data` is a live slice and the destination is the pool page just mapped at `at`.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), at as *mut u8, data.len()) };
    true
}

/// Copies title memory at `at` into `out` with a plain load. The same conditions and the same `shortcut:` as [`title_store`].
#[cfg(windows)]
pub(crate) fn title_load(at: u64, out: &mut [u8]) -> bool {
    // SAFETY: see `title_store`; `out` is a live slice.
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), out.len()) };
    true
}

/// Maps the whole section `handle` (a handle of this process) read-only; length 0 maps all of it. The address, or `None`.
#[cfg(windows)]
pub(crate) fn section_view_map(handle: usize) -> Option<u64> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MapViewOfFile(h: *mut std::ffi::c_void, access: u32, high: u32, low: u32, n: usize) -> *mut std::ffi::c_void;
    }
    const FILE_MAP_READ: u32 = 4;
    // SAFETY: a mapping call with a handle value and no pointers in; a bad handle returns null.
    let p = unsafe { MapViewOfFile(handle as *mut _, FILE_MAP_READ, 0, 0, 0) };
    (!p.is_null()).then_some(p as u64)
}

/// Unmaps a view made by [`section_view_map`].
#[cfg(windows)]
pub(crate) fn section_view_unmap(base: u64) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn UnmapViewOfFile(p: *const std::ffi::c_void) -> i32;
    }
    // SAFETY: `base` came from `MapViewOfFile` and is unmapped once, when its section is closed.
    unsafe { UnmapViewOfFile(base as *const _) };
}

// ---------------------------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests;
