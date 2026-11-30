//! `TESSERA_WATCH_PROBE=1`: a probe, not a behaviour. It answers three questions about Windows write-watch for the
//! ranges the native copy stage reads (docs/STATE.md, "The intro in `victory-linux-nvidia`, and a port plan"):
//!
//! 1. Is the memory behind each site watchable? Each distinct range (site, base, size) gets one `GetWriteWatch` without reset
//!    the first time it is seen.
//! 2. What does one asking cost? Once per `ExecuteCommandLists`, one `GetWriteWatch` over the largest watchable range seen so
//!    far, and one over the largest watchable descriptor heap, both with `WRITE_WATCH_FLAG_RESET` (no other code in the
//!    tree reads write-watch state, see the module tests' note and the report), timed with `QueryPerformanceCounter`.
//! 3. How do the pages the watch reports compare with the changed 64 KiB slots the native side counts? The pages of
//!    each asking are converted to distinct 64 KiB blocks.
//!
//! Lines start `tessera-watch:` and go out with the shim's `tessera-shim:` presents line (every 60 Presents). They hold
//! addresses and counts only. Switched off, every call site costs one load of a cached flag and a branch.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Most distinct ranges kept; later new ranges are counted in `over_cap` and not probed.
pub(crate) const CAP: usize = 4096;
/// Not-watchable ranges per site that get a `VirtualQuery` (note 29: the call is slow in big regions).
pub(crate) const QUERIES_PER_SITE: usize = 4;
/// What a root view with no known buffer behind its address is probed over.
pub(crate) const FIXED_SPAN: u64 = 4 << 20;
/// The kernel's write-watch granularity, as the fork's `KERNEL_PAGE` (`watch.rs:38`).
pub(crate) const KERNEL_PAGE: u64 = 4096;
const BLOCK_64K: u64 = 64 << 10;

/// Whether the probe is on. Read once.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_WATCH_PROBE").is_some_and(|v| v == "1"))
}

/// With `TESSERA_WATCH_PROBE_NO_RESET=1` the per-Execute asking does not reset, so pages written are cumulative.
fn reset_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("TESSERA_WATCH_PROBE_NO_RESET").is_some_and(|v| v == "1"))
}

/// Where in the copy stage a range comes from.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Site {
    DescriptorHeap,
    /// A root view whose address lies inside a buffer the shim created: from the address to the end of that buffer.
    RootView,
    /// A root view whose address is in no buffer the shim knows: the first [`FIXED_SPAN`] bytes from the address.
    RootViewFixed,
    VertexBuffer,
    IndexBuffer,
    /// A texture placed on memory other than its own committed allocation.
    Texture,
    /// A placed 2D, one-mip, R8 texture of 3840x2160 or 1920x1080: the intro video's planes.
    VideoPlane,
}

impl Site {
    pub(crate) const ALL: [Site; 7] = [
        Site::DescriptorHeap,
        Site::RootView,
        Site::RootViewFixed,
        Site::VertexBuffer,
        Site::IndexBuffer,
        Site::Texture,
        Site::VideoPlane,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Site::DescriptorHeap => "descriptor_heap",
            Site::RootView => "root_view",
            Site::RootViewFixed => "root_view_fixed",
            Site::VertexBuffer => "vertex_buffer",
            Site::IndexBuffer => "index_buffer",
            Site::Texture => "texture",
            Site::VideoPlane => "video_plane",
        }
    }

    fn index(self) -> usize {
        Site::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }
}

/// What the first `GetWriteWatch` said about a range.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Verdict {
    Unknown,
    Watchable,
    /// Not watchable: the return value and `GetLastError`.
    No { status: u32, last_error: u32 },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub site: Site,
    pub base: u64,
    pub size: u64,
    pub verdict: Verdict,
}

/// `VirtualQuery` of a not-watchable range's base.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Query {
    pub kind: u32,
    pub state: u32,
    pub alloc_protect: u32,
    pub protect: u32,
    pub region: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    pub entry: Entry,
    pub query: Option<Query>,
    pub printed: bool,
}

#[derive(PartialEq, Eq, Debug)]
pub(crate) enum Insert {
    /// A new range, at this index of the table.
    New(usize),
    Seen,
    /// New, but the table is full.
    Full,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct SiteSummary {
    pub ranges: u64,
    pub watchable: u64,
    pub unwatchable: u64,
    pub unknown: u64,
    pub watchable_bytes: u64,
    pub unwatchable_bytes: u64,
}

/// The distinct ranges seen, capped at [`CAP`].
#[derive(Default)]
pub(crate) struct Table {
    entries: Vec<Entry>,
    index: HashMap<(Site, u64, u64), usize>,
    pub over_cap: u64,
    samples: Vec<Sample>,
    best: Option<usize>,
    best_heap: Option<usize>,
}

impl Table {
    pub(crate) fn insert(&mut self, site: Site, base: u64, size: u64) -> Insert {
        if self.index.contains_key(&(site, base, size)) {
            return Insert::Seen;
        }
        if self.entries.len() >= CAP {
            self.over_cap += 1;
            return Insert::Full;
        }
        let at = self.entries.len();
        self.entries.push(Entry { site, base, size, verdict: Verdict::Unknown });
        self.index.insert((site, base, size), at);
        Insert::New(at)
    }

    pub(crate) fn entry(&self, at: usize) -> Entry {
        self.entries[at]
    }

    /// Records the first answer; keeps the largest watchable range (heaps apart from the rest).
    pub(crate) fn set_verdict(&mut self, at: usize, verdict: Verdict) {
        self.entries[at].verdict = verdict;
        if verdict == Verdict::Watchable {
            let slot = if self.entries[at].site == Site::DescriptorHeap { &mut self.best_heap } else { &mut self.best };
            let bigger = slot.is_none_or(|b| self.entries[b].size < self.entries[at].size);
            if bigger {
                *slot = Some(at);
            }
        }
    }

    /// The largest watchable range of any site but the descriptor heap, and the largest watchable descriptor heap.
    pub(crate) fn targets(&self) -> (Option<Entry>, Option<Entry>) {
        (self.best.map(|b| self.entries[b]), self.best_heap.map(|b| self.entries[b]))
    }

    /// Whether another not-watchable range of this site still gets a `VirtualQuery`; takes the place.
    pub(crate) fn want_query(&mut self, site: Site) -> bool {
        self.samples.iter().filter(|s| s.entry.site == site).count() < QUERIES_PER_SITE
    }

    pub(crate) fn add_sample(&mut self, entry: Entry, query: Option<Query>) {
        self.samples.push(Sample { entry, query, printed: false });
    }

    pub(crate) fn summary(&self) -> [SiteSummary; 7] {
        let mut out = [SiteSummary::default(); 7];
        for e in &self.entries {
            let s = &mut out[e.site.index()];
            s.ranges += 1;
            match e.verdict {
                Verdict::Unknown => s.unknown += 1,
                Verdict::Watchable => {
                    s.watchable += 1;
                    s.watchable_bytes += e.size;
                }
                Verdict::No { .. } => {
                    s.unwatchable += 1;
                    s.unwatchable_bytes += e.size;
                }
            }
        }
        out
    }

    /// Samples not yet printed, marked printed.
    pub(crate) fn take_new_samples(&mut self) -> Vec<Sample> {
        let mut out = Vec::new();
        for s in &mut self.samples {
            if !s.printed {
                s.printed = true;
                out.push(*s);
            }
        }
        out
    }
}

/// Buffers the shim created, by base: a root view's window is from its address to the end of the containing buffer.
/// shortcut: entries are never removed when a title releases a resource, and aliasing placed buffers are searched only
/// a few entries back; a stale or missed entry puts a root view in `root_view_fixed` or gives it a wrong window.
#[derive(Default)]
pub(crate) struct Buffers {
    by_base: BTreeMap<u64, u64>,
}

impl Buffers {
    pub(crate) fn add(&mut self, base: u64, size: u64) {
        let slot = self.by_base.entry(base).or_insert(size);
        *slot = (*slot).max(size);
    }

    /// `(base, size)` of a buffer holding `address`.
    pub(crate) fn containing(&self, address: u64) -> Option<(u64, u64)> {
        self.by_base
            .range(..=address)
            .rev()
            .take(8)
            .find(|&(&base, &size)| address < base.saturating_add(size))
            .map(|(&b, &s)| (b, s))
    }
}

/// The range a root view at `address` is probed over, and its site.
pub(crate) fn root_view_window(buffers: &Buffers, address: u64) -> (Site, u64, u64) {
    match buffers.containing(address) {
        Some((base, size)) => (Site::RootView, address, base + size - address),
        None => (Site::RootViewFixed, address, FIXED_SPAN),
    }
}

/// The 4 KiB-aligned span a `GetWriteWatch` over `[base, base + size)` is asked about: `(start, length)`.
pub(crate) fn page_span(base: u64, size: u64) -> (u64, u64) {
    let start = base & !(KERNEL_PAGE - 1);
    let end = (base + size).div_ceil(KERNEL_PAGE) * KERNEL_PAGE;
    (start, end - start)
}

/// Distinct 64 KiB blocks touched by the written pages. Block `n` is `(address - origin) / 64 KiB`: with `origin` 0 the blocks
/// are aligned in the address space, with the range's base they count from the window the native side reads.
pub(crate) fn blocks_64k(pages: &[usize], origin: u64) -> u64 {
    let block = |a: usize| (a as u64).wrapping_sub(origin) / BLOCK_64K;
    if pages.windows(2).all(|w| w[0] <= w[1]) {
        let mut n = 0;
        let mut last = None;
        for &a in pages {
            let b = block(a);
            if last != Some(b) {
                n += 1;
                last = Some(b);
            }
        }
        n
    } else {
        let mut v: Vec<u64> = pages.iter().map(|&a| block(a)).collect();
        v.sort_unstable();
        v.dedup();
        v.len() as u64
    }
}

/// One period of askings of one range.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct AskPeriod {
    pub calls: u64,
    pub failed: u64,
    pub last_status: u32,
    pub last_error: u32,
    pub nanos: u64,
    pub max_nanos: u64,
    pub pages: u64,
    pub max_pages: u64,
    pub abs_blocks: u64,
    pub max_abs_blocks: u64,
    pub rel_blocks: u64,
    pub max_rel_blocks: u64,
    pub bytes: u64,
}

impl AskPeriod {
    pub(crate) fn add(&mut self, r: &AskRecord) {
        self.calls += 1;
        self.nanos += r.nanos;
        self.max_nanos = self.max_nanos.max(r.nanos);
        self.bytes += r.bytes;
        if r.status != 0 {
            self.failed += 1;
            self.last_status = r.status;
            self.last_error = r.last_error;
            return;
        }
        self.pages += r.pages;
        self.max_pages = self.max_pages.max(r.pages);
        self.abs_blocks += r.abs_blocks;
        self.max_abs_blocks = self.max_abs_blocks.max(r.abs_blocks);
        self.rel_blocks += r.rel_blocks;
        self.max_rel_blocks = self.max_rel_blocks.max(r.rel_blocks);
    }
}

/// One asking.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct AskRecord {
    pub status: u32,
    pub last_error: u32,
    pub nanos: u64,
    pub bytes: u64,
    pub pages: u64,
    pub abs_blocks: u64,
    pub rel_blocks: u64,
}

fn us(nanos: u64) -> f64 {
    nanos as f64 / 1e3
}

pub(crate) fn format_sites(period: u64, summary: &[SiteSummary; 7], over_cap: u64) -> Vec<String> {
    let mut lines = Vec::new();
    for (site, s) in Site::ALL.iter().zip(summary) {
        if s.ranges == 0 {
            continue;
        }
        lines.push(format!(
            "tessera-watch: sites period={period} site={} ranges={} watchable={} not_watchable={} unknown={} watchable_bytes={} not_watchable_bytes={} over_cap={over_cap}",
            site.name(),
            s.ranges,
            s.watchable,
            s.unwatchable,
            s.unknown,
            s.watchable_bytes,
            s.unwatchable_bytes,
        ));
    }
    if lines.is_empty() {
        lines.push(format!("tessera-watch: sites period={period} ranges=0 over_cap={over_cap}"));
    }
    lines
}

pub(crate) fn format_sample(period: u64, s: &Sample) -> String {
    let (status, error) = match s.entry.verdict {
        Verdict::No { status, last_error } => (status, last_error),
        _ => (0, 0),
    };
    let query = match s.query {
        Some(q) => format!(
            "type={:#x} state={:#x} alloc_protect={:#x} protect={:#x} region={:#x}",
            q.kind, q.state, q.alloc_protect, q.protect, q.region
        ),
        None => "query=none".to_owned(),
    };
    format!(
        "tessera-watch: not_watchable period={period} site={} base={:#x} size={:#x} status={status:#x} last_error={error} {query}",
        s.entry.site.name(),
        s.entry.base,
        s.entry.size,
    )
}

pub(crate) fn format_ask(label: &str, period: u64, target: Option<Entry>, reset: bool, p: &AskPeriod) -> String {
    let at = match target {
        Some(t) => format!("site={} base={:#x} size={:#x}", t.site.name(), t.base, t.size),
        None => "site=none".to_owned(),
    };
    format!(
        "tessera-watch: {label} period={period} {at} reset={} calls={} failed={} last_status={:#x} last_error={} total_us={:.1} max_us={:.1} pages_sum={} pages_max={} blocks64k_aligned_sum={} blocks64k_aligned_max={} blocks64k_from_base_sum={} blocks64k_from_base_max={} bytes_covered={}",
        u8::from(reset),
        p.calls,
        p.failed,
        p.last_status,
        p.last_error,
        us(p.nanos),
        us(p.max_nanos),
        p.pages,
        p.max_pages,
        p.abs_blocks,
        p.max_abs_blocks,
        p.rel_blocks,
        p.max_rel_blocks,
        p.bytes,
    )
}

// State. The table and the buffers are touched from the title's recording threads and the submit thread; the asking
// state only from threads in `ExecuteCommandLists`.
fn table() -> MutexGuard<'static, Table> {
    static T: OnceLock<Mutex<Table>> = OnceLock::new();
    T.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn buffers() -> MutexGuard<'static, Buffers> {
    static B: OnceLock<Mutex<Buffers>> = OnceLock::new();
    B.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Asking {
    pages: Vec<usize>,
    main: AskPeriod,
    heap: AskPeriod,
    main_target: Option<Entry>,
    heap_target: Option<Entry>,
}

fn asking() -> MutexGuard<'static, Asking> {
    static A: OnceLock<Mutex<Asking>> = OnceLock::new();
    A.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

static EXECUTES_ASKED: AtomicU64 = AtomicU64::new(0);

/// Notes a range at a copy-stage site. The first sight of a range is probed (outside the table's lock).
pub(crate) fn note_range(site: Site, base: u64, size: u64) {
    if base == 0 || size == 0 {
        return;
    }
    let (at, entry) = {
        let mut t = table();
        match t.insert(site, base, size) {
            Insert::New(at) => (at, t.entry(at)),
            Insert::Seen | Insert::Full => return,
        }
    };
    let (start, length) = page_span(entry.base, entry.size);
    let verdict = match sys::probe(start, length) {
        Ok(()) => Verdict::Watchable,
        Err((status, last_error)) => Verdict::No { status, last_error },
    };
    let query = match verdict {
        Verdict::No { .. } if table().want_query(site) => Some(sys::query(entry.base)),
        _ => None,
    };
    let mut t = table();
    t.set_verdict(at, verdict);
    if let Verdict::No { .. } = verdict
        && let Some(q) = query
    {
        let mut e = entry;
        e.verdict = verdict;
        t.add_sample(e, q);
    }
}

/// A root view at `address` (any of the six forms).
pub(crate) fn note_root_view(address: u64) {
    let (site, base, size) = root_view_window(&buffers(), address);
    note_range(site, base, size);
}

/// A buffer or a texture the shim created, at `address`. `buffer` is the D3D12 buffer dimension; `own` is a committed
/// allocation in the shim's own memory, which is not title memory and is not a texture site.
pub(crate) fn note_resource(dimension: u32, own: bool, address: u64, size: u64, width: u64, height: u32, mips: u16, format: u32) {
    const BUFFER: u32 = 1;
    const TEXTURE_2D: u32 = 3;
    const R8_UNORM: u32 = 61;
    if dimension == BUFFER {
        buffers().add(address, size);
    } else if dimension == TEXTURE_2D && !own {
        let plane = format == R8_UNORM && mips == 1 && matches!((width, height), (3840, 2160) | (1920, 1080));
        note_range(if plane { Site::VideoPlane } else { Site::Texture }, address, size);
    }
}

/// Once per `ExecuteCommandLists`: one asking over the largest watchable range, one over the largest watchable heap.
pub(crate) fn ask_per_execute() {
    EXECUTES_ASKED.fetch_add(1, Relaxed);
    let (main, heap) = table().targets();
    let reset = reset_wanted();
    let mut a = asking();
    if let Some(t) = main {
        a.main_target = Some(t);
        let r = ask_one(&mut a.pages, t, reset);
        a.main.add(&r);
    }
    if let Some(t) = heap {
        a.heap_target = Some(t);
        let r = ask_one(&mut a.pages, t, reset);
        a.heap.add(&r);
    }
}

/// Mirrors the fork's `kernel_written` (`watch.rs:703-760`): the answer buffer holds one entry per 4 KiB page of the range and
/// is made before the timer starts; one `GetWriteWatch` with `WRITE_WATCH_FLAG_RESET` (`watch.rs:704`) unless `reset` is
/// off. The fork's loop in pieces (`watch_chunk`) is not mirrored: a buffer that holds every page cannot fill.
fn ask_one(buf: &mut Vec<usize>, t: Entry, reset: bool) -> AskRecord {
    let (start, length) = page_span(t.base, t.size);
    let capacity = (length / KERNEL_PAGE) as usize;
    if buf.len() < capacity {
        buf.resize(capacity, 0);
    }
    let r = sys::ask(start, length, buf, reset);
    let mut rec = AskRecord { status: r.status, last_error: r.last_error, nanos: r.nanos, bytes: length, ..AskRecord::default() };
    if r.status == 0 {
        let found = &buf[..r.pages.min(buf.len())];
        rec.pages = found.len() as u64;
        rec.abs_blocks = blocks_64k(found, 0);
        rec.rel_blocks = blocks_64k(found, t.base);
    }
    rec
}

/// The lines for the period that ends at this Present; the periods restart.
pub(crate) fn period_lines(period: u64) -> Vec<String> {
    let mut lines = Vec::new();
    let (summary, over_cap, samples) = {
        let mut t = table();
        (t.summary(), t.over_cap, t.take_new_samples())
    };
    lines.extend(format_sites(period, &summary, over_cap));
    lines.extend(samples.iter().map(|s| format_sample(period, s)));
    let mut a = asking();
    let reset = reset_wanted();
    let (main, heap) = (std::mem::take(&mut a.main), std::mem::take(&mut a.heap));
    lines.push(format_ask("ask", period, a.main_target, reset, &main));
    lines.push(format_ask("ask_heap", period, a.heap_target, reset, &heap));
    lines
}

pub(crate) struct Asked {
    pub status: u32,
    pub last_error: u32,
    pub nanos: u64,
    pub pages: usize,
}

/// The Windows calls. Declared as `diag.rs` and `queue.rs` declare theirs (`extern "system"` in a `kernel32` block). Elsewhere
/// every call fails, which only the unit tests see.
#[cfg(windows)]
mod sys {
    use super::{Asked, Query};
    use std::ffi::c_void;

    #[repr(C)]
    struct MemoryBasicInformation {
        base_address: *mut c_void,
        allocation_base: *mut c_void,
        allocation_protect: u32,
        partition_id: u16,
        region_size: usize,
        state: u32,
        protect: u32,
        kind: u32,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<MemoryBasicInformation>() == 48);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetWriteWatch(
            flags: u32,
            base: *mut c_void,
            size: usize,
            addresses: *mut *mut c_void,
            count: *mut usize,
            granularity: *mut u32,
        ) -> u32;
        fn GetLastError() -> u32;
        fn VirtualQuery(address: *const c_void, info: *mut MemoryBasicInformation, length: usize) -> usize;
        fn QueryPerformanceCounter(count: *mut i64) -> i32;
        fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
    }

    const WRITE_WATCH_FLAG_RESET: u32 = 1;

    fn ticks() -> i64 {
        let mut c = 0;
        // SAFETY: a valid out pointer.
        unsafe { QueryPerformanceCounter(&mut c) };
        c
    }

    fn frequency() -> i64 {
        static F: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
        *F.get_or_init(|| {
            let mut f = 0;
            // SAFETY: a valid out pointer.
            unsafe { QueryPerformanceFrequency(&mut f) };
            f.max(1)
        })
    }

    /// `GetWriteWatch` without reset over `[start, start + length)`, room for one address. `Err((return value, GetLastError))`.
    pub(super) fn probe(start: u64, length: u64) -> Result<(), (u32, u32)> {
        let mut found = [std::ptr::null_mut::<c_void>(); 1];
        let (mut count, mut granularity) = (1usize, 0u32);
        // SAFETY: room for `count` addresses; the call reads no memory of the range.
        let status = unsafe {
            GetWriteWatch(0, start as *mut c_void, length as usize, found.as_mut_ptr(), &mut count, &mut granularity)
        };
        if status == 0 {
            Ok(())
        } else {
            // SAFETY: reads the calling thread's last error.
            Err((status, unsafe { GetLastError() }))
        }
    }

    /// One asking, timed around the call only. `buf` holds an entry per page of the range.
    pub(super) fn ask(start: u64, length: u64, buf: &mut [usize], reset: bool) -> Asked {
        let mut count = buf.len();
        let mut granularity = 0u32;
        let begin = ticks();
        // SAFETY: the buffer holds `count` entries.
        let status = unsafe {
            GetWriteWatch(
                if reset { WRITE_WATCH_FLAG_RESET } else { 0 },
                start as *mut c_void,
                length as usize,
                buf.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        let end = ticks();
        // SAFETY: reads the calling thread's last error.
        let last_error = if status == 0 { 0 } else { unsafe { GetLastError() } };
        let nanos = ((end - begin).max(0) as u128 * 1_000_000_000 / frequency() as u128) as u64;
        Asked { status, last_error, nanos, pages: if status == 0 { count } else { 0 } }
    }

    pub(super) fn query(base: u64) -> Option<Query> {
        // SAFETY: an all-zero block is a valid out parameter.
        let mut info: MemoryBasicInformation = unsafe { std::mem::zeroed() };
        // SAFETY: VirtualQuery writes at most `length` bytes of the block and reads nothing at the address.
        let n = unsafe { VirtualQuery(base as *const c_void, &mut info, size_of::<MemoryBasicInformation>()) };
        (n != 0).then_some(Query {
            kind: info.kind,
            state: info.state,
            alloc_protect: info.allocation_protect,
            protect: info.protect,
            region: info.region_size as u64,
        })
    }
}

#[cfg(not(windows))]
mod sys {
    use super::{Asked, Query};

    pub(super) fn probe(_: u64, _: u64) -> Result<(), (u32, u32)> {
        Err((u32::MAX, 0))
    }

    pub(super) fn ask(_: u64, _: u64, _: &mut [usize], _: bool) -> Asked {
        Asked { status: u32::MAX, last_error: 0, nanos: 0, pages: 0 }
    }

    pub(super) fn query(_: u64) -> Option<Query> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_dedupes_by_site_base_and_size_and_caps() {
        let mut t = Table::default();
        assert_eq!(t.insert(Site::RootView, 0x1000, 0x2000), Insert::New(0));
        assert_eq!(t.insert(Site::RootView, 0x1000, 0x2000), Insert::Seen);
        assert_eq!(t.insert(Site::RootView, 0x1000, 0x3000), Insert::New(1));
        assert_eq!(t.insert(Site::Texture, 0x1000, 0x2000), Insert::New(2));
        for i in 3..CAP as u64 {
            assert!(matches!(t.insert(Site::VertexBuffer, 0x10_0000 + i * 16, 16), Insert::New(_)));
        }
        assert_eq!(t.insert(Site::VertexBuffer, 0xdead_0000, 16), Insert::Full);
        assert_eq!(t.insert(Site::VertexBuffer, 0xdead_0000, 16), Insert::Full);
        assert_eq!(t.over_cap, 2);
        assert_eq!(t.insert(Site::RootView, 0x1000, 0x2000), Insert::Seen);
    }

    #[test]
    fn the_largest_watchable_range_is_kept_apart_from_heaps() {
        let mut t = Table::default();
        let a = match t.insert(Site::RootView, 0x10_0000, 171 << 20) { Insert::New(i) => i, _ => panic!() };
        let b = match t.insert(Site::RootViewFixed, 0x20_0000, 4 << 20) { Insert::New(i) => i, _ => panic!() };
        let h = match t.insert(Site::DescriptorHeap, 0x30_0000, 32 << 20) { Insert::New(i) => i, _ => panic!() };
        let c = match t.insert(Site::Texture, 0x40_0000, 500 << 20) { Insert::New(i) => i, _ => panic!() };
        t.set_verdict(b, Verdict::Watchable);
        t.set_verdict(a, Verdict::Watchable);
        t.set_verdict(h, Verdict::Watchable);
        t.set_verdict(c, Verdict::No { status: u32::MAX, last_error: 87 });
        let (main, heap) = t.targets();
        assert_eq!(main.map(|e| e.size), Some(171 << 20));
        assert_eq!(heap.map(|e| e.site), Some(Site::DescriptorHeap));
    }

    #[test]
    fn the_summary_counts_by_site() {
        let mut t = Table::default();
        let Insert::New(a) = t.insert(Site::RootView, 0x1000, 0x1000) else { panic!() };
        let Insert::New(b) = t.insert(Site::RootView, 0x9000, 0x4000) else { panic!() };
        t.set_verdict(a, Verdict::Watchable);
        t.set_verdict(b, Verdict::No { status: u32::MAX, last_error: 87 });
        let s = t.summary()[Site::RootView.index()];
        assert_eq!(
            s,
            SiteSummary { ranges: 2, watchable: 1, unwatchable: 1, unknown: 0, watchable_bytes: 0x1000, unwatchable_bytes: 0x4000 }
        );
        let lines = format_sites(3, &t.summary(), 0);
        assert_eq!(
            lines,
            ["tessera-watch: sites period=3 site=root_view ranges=2 watchable=1 not_watchable=1 unknown=0 watchable_bytes=4096 not_watchable_bytes=16384 over_cap=0"]
        );
    }

    #[test]
    fn queries_are_limited_per_site_and_samples_print_once() {
        let mut t = Table::default();
        let e = Entry { site: Site::VertexBuffer, base: 0x1000, size: 8, verdict: Verdict::No { status: u32::MAX, last_error: 87 } };
        for _ in 0..QUERIES_PER_SITE {
            assert!(t.want_query(Site::VertexBuffer));
            t.add_sample(e, None);
        }
        assert!(!t.want_query(Site::VertexBuffer));
        assert!(t.want_query(Site::IndexBuffer));
        assert_eq!(t.take_new_samples().len(), QUERIES_PER_SITE);
        assert!(t.take_new_samples().is_empty());
    }

    #[test]
    fn a_root_view_window_runs_to_the_end_of_its_buffer() {
        let mut b = Buffers::default();
        b.add(0x1000_0000, 171 << 20);
        b.add(0x2000_0000, 0x1000);
        assert_eq!(root_view_window(&b, 0x1000_0000 + 0x8000), (Site::RootView, 0x1000_8000, (171 << 20) - 0x8000));
        assert_eq!(root_view_window(&b, 0x3000_0000), (Site::RootViewFixed, 0x3000_0000, FIXED_SPAN));
        // One byte past the end of the second buffer.
        assert_eq!(root_view_window(&b, 0x2000_1000).0, Site::RootViewFixed);
    }

    #[test]
    fn page_spans_are_whole_pages() {
        assert_eq!(page_span(0x1000, 0x1000), (0x1000, 0x1000));
        assert_eq!(page_span(0x1800, 0x1000), (0x1000, 0x2000));
        assert_eq!(page_span(0x1000, 1), (0x1000, 0x1000));
    }

    #[test]
    fn pages_become_distinct_64k_blocks() {
        let p = |n: u64| (0x10_0000 + n * 4096) as usize;
        // Pages 0, 1, 15 are in block 0; page 16 is in block 1; page 40 in block 2.
        assert_eq!(blocks_64k(&[p(0), p(1), p(15), p(16), p(40)], 0), 3);
        assert_eq!(blocks_64k(&[], 0), 0);
        // Out of order gives the same count.
        assert_eq!(blocks_64k(&[p(40), p(0), p(16), p(15), p(1)], 0), 3);
        // Counted from a base that is 8 pages into a block: pages 0..7 are block 0, 8..23 block 1.
        let base = 0x10_0000 + 8 * 4096;
        assert_eq!(blocks_64k(&[p(8), p(15), p(23), p(24)], base), 2);
    }

    #[test]
    fn the_ask_line_has_this_format() {
        let mut p = AskPeriod::default();
        let ok = |nanos, pages, abs, rel| AskRecord { nanos, bytes: 171 << 20, pages, abs_blocks: abs, rel_blocks: rel, ..AskRecord::default() };
        p.add(&ok(250_000, 75, 60, 61));
        p.add(&ok(1_250_000, 5, 5, 5));
        p.add(&AskRecord { status: u32::MAX, last_error: 87, nanos: 10_000, bytes: 4096, ..AskRecord::default() });
        let target = Entry { site: Site::RootView, base: 0x1000_0000, size: 171 << 20, verdict: Verdict::Watchable };
        assert_eq!(
            format_ask("ask", 2, Some(target), true, &p),
            "tessera-watch: ask period=2 site=root_view base=0x10000000 size=0xab00000 reset=1 calls=3 failed=1 last_status=0xffffffff last_error=87 total_us=1510.0 max_us=1250.0 pages_sum=80 pages_max=75 blocks64k_aligned_sum=65 blocks64k_aligned_max=60 blocks64k_from_base_sum=66 blocks64k_from_base_max=61 bytes_covered=358617088"
        );
        assert!(format_ask("ask_heap", 2, None, true, &AskPeriod::default()).contains("site=none"));
    }

    #[test]
    fn the_not_watchable_line_has_this_format() {
        let e = Entry { site: Site::RootView, base: 0x7000_0000, size: 0x10000, verdict: Verdict::No { status: u32::MAX, last_error: 87 } };
        let q = Query { kind: 0x40000, state: 0x1000, alloc_protect: 4, protect: 4, region: 0x10000 };
        assert_eq!(
            format_sample(1, &Sample { entry: e, query: Some(q), printed: false }),
            "tessera-watch: not_watchable period=1 site=root_view base=0x70000000 size=0x10000 status=0xffffffff last_error=87 type=0x40000 state=0x1000 alloc_protect=0x4 protect=0x4 region=0x10000"
        );
    }

    #[test]
    fn off_is_the_default_and_noting_a_resource_fills_the_buffer_index() {
        // The test process does not set TESSERA_WATCH_PROBE.
        assert!(!enabled());
        note_resource(1, false, 0x5000_0000, 0x10_0000, 0x10_0000, 1, 1, 0);
        assert_eq!(buffers().containing(0x5000_0010), Some((0x5000_0000, 0x10_0000)));
    }
}
