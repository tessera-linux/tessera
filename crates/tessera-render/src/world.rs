//! The title's memory inside the replay process: the address range, the pool pages, the mappings.
//!
//! # The title's address range
//!
//! The trace holds title addresses verbatim. [`AddrSpace::reserve`] first asks the kernel for exactly
//! those addresses (`mmap` with `MAP_FIXED_NOREPLACE`, no access, no swap reserve). If anything lives
//! there, it takes any free range of the same size and every title address is translated by a fixed
//! offset ([`AddrSpace::host`]). The pool and its sparse mirror work in process addresses, so the mirror
//! covers the translated range either way.
//!
//! // shortcut: with a non-zero offset, addresses stored inside title memory (pointers in constant data,
//! indirect arguments, the addresses in view records) still hold title addresses and are not rewritten.
//! Draws that follow such a pointer read the wrong place. Descriptor records and call arguments are
//! translated, so scenes without pointers inside memory replay the same in both modes.
//!
//! # Live mode: the copy stage
//!
//! [`World::new_live`] makes a world whose title range is not mapped at title addresses (the title's own
//! process owns them). The range is reserved at any free place (the offset form above), and pool pages are
//! made on demand, one for each 64 KiB slot of title memory that a call of the renderer names. Before a
//! call that names `[a, a + len)` answers (`gpu_view`, `ensure_range`, `materialize`, `read`, `read_lenient`,
//! `for_each_part`, `fully_shown`), the slots of the range are staged once per submission ([`World::begin_submission`]):
//! the 64 KiB at the title address are read from this process ([`TitleSource`]), hashed, and copied into the
//! slot's pool page when the hash differs from the one of the last copy. Memory the source cannot read leaves
//! the slot unmapped (unbound on the GPU). An all-zero page that has no pool page gets none.
//!
//! // shortcut: the copy stage. It costs a read and a hash of every named page on every submission, and the
//! GPU never writes back into title memory: a buffer the GPU writes is seen by later GPU work only until the
//! title changes its page (then the title's bytes win), and the CPU never sees GPU writes. A page of the
//! title that is partly GPU output and partly CPU data is overwritten whole when the CPU part changes.
//!
//! Shared live worlds read pooled slots at their title addresses and bypass the copy stage for them.
//! Other slots keep the copy stage, with CPU mappings in the renderer's private backing range and
//! GPU-only binds at the title addresses (research/48, steps 3 and 4).
//! VIctory-xmem's `patches/mesa.patch:813` maps the driver's pages at the title address too.
//!
//! // shortcut: shared loads use the bridge's current table. A reader can see a page before the
//! bridge seeds it or while the title writes it. Capture through submission and GPU retirement
//! still need the ownership and ordering rules in research/48.
//!
//! # Page classes in live mode
//!
//! With a non-zero `PoolPlan::v_bytes` (`TESSERA_LIVE_CLASS_V=1`, `live.rs`) a page the copy stage makes is class V
//! (device-local, host-visible) unless a slot it shows lies in a range declared with [`World::add_cpu_read_range`]
//! before the page was first staged; those pages are class S. The engine declares descriptor heaps and texture memory
//! when their objects are created (`submit.rs`) and a placed texture when its image is first queued (`textures.rs`).
//! The class of a page is fixed when its pool page is made. [`World::read`], [`World::read_lenient`] and
//! [`World::for_each_part`] count the reads that touch a class V page ([`ClassCounters`]); the bytes are right either way.
//!
//! // shortcut: a page staged before its range is declared stays class V and the CPU reads it from uncached memory
//! (decision D8: 9.2 ms against 0.013 ms for a heap compare). What breaks is CPU time, not correctness. No page migrates;
//! [`ClassCounters::declared_late_v_pages`] and the V read counters say whether that is needed.
//!
//! # Pages
//!
//! Page ids of the trace map to pool pages one to one. Every allocated page is also mapped once at a
//! private address (its backing view) so that page data can be written before the page is mapped at a
//! title address, and while it is mapped at none.

use crate::RenderError;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;
use tessera_pool::{Pool, Restore, vk};
use tessera_proto::memory::{PIECE_BYTES, PageEntries, PageEntryHeader};
use tessera_proto::{PAGE_SIZE, PageClass, PageIndex};

type PoolPage = (PageClass, PageIndex);

pub(crate) const PAGE: u64 = PAGE_SIZE;

/// The process address range that stands for the title's.
pub struct AddrSpace {
    /// First title address of the range (64 KiB aligned).
    pub title_base: u64,
    /// Bytes of the range.
    pub span: u64,
    /// The process address that title address `title_base` has.
    pub host_base: u64,
    /// True when the title's own addresses were free and the offset is zero.
    pub exact: bool,
    /// The range was reserved by [`AddrSpace::reserve`] and is given back on drop; a shared range
    /// ([`AddrSpace::shared`]) belongs to the title.
    owned: bool,
}

impl AddrSpace {
    /// Reserves `span` bytes for the title range starting at `title_base`. `force_offset` skips the
    /// attempt at the exact addresses (for tests and for measuring the fallback).
    pub fn reserve(title_base: u64, span: u64, force_offset: bool) -> Result<AddrSpace, RenderError> {
        let span = span.next_multiple_of(PAGE).max(PAGE);
        if !title_base.is_multiple_of(PAGE) || title_base == 0 {
            return Err(RenderError::Memory(format!("title range start {title_base:#x} is null or not 64 KiB aligned")));
        }
        if !force_offset {
            // SAFETY: MAP_FIXED_NOREPLACE never replaces an existing mapping; a failure leaves nothing.
            let r = unsafe {
                libc::mmap(
                    title_base as *mut _,
                    span as usize,
                    libc::PROT_NONE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED_NOREPLACE,
                    -1,
                    0,
                )
            };
            if r != libc::MAP_FAILED {
                if r as u64 == title_base {
                    return Ok(AddrSpace { title_base, span, host_base: title_base, exact: true, owned: true });
                }
                // A kernel that does not know the flag treats the address as a hint.
                // SAFETY: `r` is the mapping just made, of `span` bytes.
                unsafe { libc::munmap(r, span as usize) };
            }
        }
        let host = tessera_pool::reserve(span as usize).map_err(|e| RenderError::Memory(format!("reserving {span:#x} bytes of address space: {e}")))?;
        Ok(AddrSpace { title_base, span, host_base: host as u64, exact: false, owned: true })
    }

    /// The title's own range, as it is when the pool is shared with the title's memory: process addresses are title
    /// addresses, and the range is not ours to release.
    pub fn shared(title_base: u64, span: u64) -> AddrSpace {
        AddrSpace { title_base, span, host_base: title_base, exact: true, owned: false }
    }

    /// The process address of title address `a`.
    #[inline]
    pub fn host(&self, a: u64) -> u64 {
        a.wrapping_add(self.host_base).wrapping_sub(self.title_base)
    }

    /// True when `[a, a + len)` lies inside the range.
    #[inline]
    pub fn contains(&self, a: u64, len: u64) -> bool {
        a >= self.title_base && a.checked_add(len).is_some_and(|e| e <= self.title_base + self.span)
    }
}

impl Drop for AddrSpace {
    fn drop(&mut self) {
        if !self.owned {
            return;
        }
        // SAFETY: the range was reserved by `reserve` and the pool that mapped into it is dropped first
        // (see `World`).
        unsafe { libc::munmap(self.host_base as *mut _, self.span as usize) };
    }
}

struct Backing {
    ptr: *mut u8,
    len: usize,
}

impl Backing {
    fn reserve(plan: PoolPlan) -> Result<Self, RenderError> {
        let pages = (plan.s_bytes + plan.v_bytes) / PAGE + 16;
        let len = (pages * PAGE) as usize;
        let ptr = tessera_pool::reserve(len).map_err(|e| RenderError::Memory(format!("reserving backing views: {e}")))?;
        Ok(Self { ptr, len })
    }
}

impl Drop for Backing {
    fn drop(&mut self) {
        // SAFETY: made by `tessera_pool::reserve`; the pool is dropped first.
        let _ = unsafe { tessera_pool::release(self.ptr, self.len) };
    }
}

/// Counters of what the memory records did.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryStats {
    /// Records applied.
    pub records: u64,
    /// Slots shown at title addresses (real pages and data-less ids both count).
    pub slots_shown: u64,
    /// Of those, slots mapped in this process (the page has bytes).
    pub pages_mapped: u64,
    /// Slots unmapped.
    pub slots_unmapped: u64,
    /// Page entries written from Pages chunks.
    pub entries_applied: u64,
    /// Bytes written from Pages chunks.
    pub bytes_written: u64,
    /// Page entries that name a page id nobody allocated (the data is dropped).
    pub entries_for_unknown_pages: u64,
    /// Frees that failed because the pages were still mapped.
    pub frees_refused: u64,
    /// Mappings of a page id nobody allocated.
    pub maps_of_unknown_pages: u64,
    /// Page ids allocated by the trace.
    pub ids_allocated: u64,
    /// Ids that got a pool page because page data arrived for them.
    pub ids_real_from_data: u64,
    /// Ids that got a pool page (zero filled) because a draw, dispatch or copy writes their range.
    pub ids_real_from_writes: u64,
    /// Ids that got a pool page because the CPU wrote them (`World::write`).
    pub ids_real_from_cpu: u64,
    /// Pool pages in class S and class V.
    pub real_pages: [u64; 2],
    /// Distinct title pages named by a range the GPU reads or writes, that show a pool page.
    pub gpu_named_real: u64,
    /// Distinct title pages named by such a range that show a data-less id (no pool page: the GPU reads zeros).
    pub gpu_named_virtual: u64,
    /// Distinct title pages named by such a range that show nothing at all.
    pub gpu_named_unmapped: u64,
    /// Nanoseconds spent in `Pool::map_pages`/`unmap` for the memory records and upgrades.
    pub map_ns: u64,
    /// Nanoseconds spent allocating pool pages.
    pub alloc_ns: u64,
}

#[derive(Clone, Copy)]
enum Page {
    /// Allocated by the trace; no pool page and no data (reads as zero on the GPU: never bound).
    Virtual,
    Real { class: PageClass, p: PageIndex, backing: u32 },
}

struct St {
    pages: HashMap<u32, Page>,
    /// Title slot (from `space.title_base`) to page id + 1; 0 for nothing.
    slots: Vec<u32>,
    /// Slots each id is shown at (small lists).
    shown_at: HashMap<u32, Vec<u32>>,
    next_backing: u32,
    /// Bit per slot: named by a GPU range already (so each page is counted once).
    named: Vec<u64>,
    /// Slot ranges (first, count) whose pages the renderer reads on the CPU: class S in a mixed pool.
    s_ranges: Vec<(u32, u32)>,
    /// Bit per slot: declared one at a time by [`World::add_cpu_read_range`] (live mode); also class S.
    cpu_bits: Vec<u64>,
    stats: MemoryStats,
}

/// How the pool is sized and which class each page gets.
#[derive(Clone, Copy, Debug)]
pub struct PoolPlan {
    /// Class of pages the renderer reads on the CPU (and of everything when `v_bytes` is 0).
    pub s_bytes: u64,
    /// Video memory bytes; 0 puts every page in S.
    pub v_bytes: u64,
}

/// The title's memory.
pub struct World {
    /// The pool; dropped before the address ranges.
    pub pool: Arc<Pool>,
    /// The title's range.
    pub space: AddrSpace,
    backing: Backing,
    plan: PoolPlan,
    st: RefCell<St>,
    /// The device address of the sparse mirror's first byte.
    mirror_bda: u64,
    /// The copy stage (live mode only).
    live: Option<LiveMem>,
    /// CPU reads that touched a class V page: (calls, bytes of the call ranges that lie on class V pages).
    v_reads: Cell<(u64, u64)>,
    /// Pages already in class V when a range over them was declared.
    declared_late_v: Cell<u64>,
}

/// The class counters printed on the live `tessera-mem:` line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClassCounters {
    /// Pool pages in class S now.
    pub pages_s: u64,
    /// Pool pages in class V now.
    pub pages_v: u64,
    /// CPU reads (`read`, `read_lenient`, `for_each_part` calls) that touched a class V page.
    pub v_read_calls: u64,
    /// Bytes of those reads that lie on class V pages.
    pub v_read_bytes: u64,
    /// Pages that were class V already when a range over them was declared (the gap of the module documentation).
    pub declared_late_v_pages: u64,
}

/// What [`World::probe`] found.
#[derive(Clone, Copy, Debug, Default)]
pub struct RangeProbe {
    /// The range lies outside the title range.
    pub outside: bool,
    /// Slots in the range.
    pub slots: u64,
    /// Slots that show a page.
    pub shown: u64,
    /// Slots whose page has pool memory with bytes.
    pub real: u64,
    /// Slots staged from title memory in the current submission.
    pub staged: u64,
    /// Non-zero 8-byte words among the first 256 KiB of the range.
    pub nonzero_words: u64,
}

impl std::fmt::Display for RangeProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.outside {
            return write!(f, "OUTSIDE the title range");
        }
        write!(f, "{} slots: {} shown, {} with bytes, {} staged now; {} non-zero words in the first 256 KiB", self.slots, self.shown, self.real, self.staged, self.nonzero_words)
    }
}

/// Where the copy stage reads title memory from.
pub trait TitleSource {
    /// Copies the bytes at title address `addr` into `out` and returns how many were copied before the first
    /// byte that cannot be read (all of them when everything can be).
    /// In a shared world this runs under the pool's mapping lock to keep overlays out of the source range.
    fn read(&self, addr: u64, out: &mut [u8]) -> usize;

    /// This source as one that several threads may read at once, if it is (the copy stage splits a run over threads only
    /// then).
    fn as_sync(&self) -> Option<&(dyn TitleSource + Sync)> {
        None
    }

    /// Stores `data` at title address `addr` and returns how many bytes were stored before the first byte that cannot
    /// be written (read-back, `readback.rs`). A source that cannot write answers 0.
    fn write(&self, _addr: u64, _data: &[u8]) -> usize {
        0
    }
}

/// The title's memory in this very process (Wine runs the title and the unix library in one process): read through
/// `process_vm_readv` on our own pid, which answers a short count for unmapped memory instead of faulting.
pub struct SelfMemory;

impl TitleSource for SelfMemory {
    fn as_sync(&self) -> Option<&(dyn TitleSource + Sync)> {
        Some(self)
    }

    fn read(&self, addr: u64, out: &mut [u8]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let local = libc::iovec { iov_base: out.as_mut_ptr().cast(), iov_len: out.len() };
        let remote = libc::iovec { iov_base: addr as *mut _, iov_len: out.len() };
        // SAFETY: both iovecs describe one range each; the local one is the caller's buffer; the remote range is read by
        // the kernel, which fails with a short count or an error for memory that is not mapped.
        let n = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
        if n >= 0 {
            return n as usize;
        }
        // A sandbox may refuse the call (EPERM, ENOSYS): read `/proc/self/mem`, which also answers a short count or an
        // error for unmapped memory. Not measured under Proton; `docs/research/21-live-link.md` lists it.
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if errno != libc::EPERM && errno != libc::ENOSYS && errno != libc::EACCES {
            return 0;
        }
        use std::os::unix::fs::FileExt;
        static MEM: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
        let Some(f) = MEM.get_or_init(|| std::fs::File::open("/proc/self/mem").ok()) else { return 0 };
        f.read_at(out, addr).unwrap_or(0)
    }

    /// Stores through `process_vm_writev` on our own pid, not a plain store: the title may free or protect the range
    /// between the translation that noted it and the landing, and a plain store would then fault in the title's
    /// process. The syscall answers a short count or an error instead, and it honours the page protection (a
    /// read-only page is not written). Only a sandbox refusal (EPERM, ENOSYS, EACCES) falls back to `/proc/self/mem`.
    fn write(&self, addr: u64, data: &[u8]) -> usize {
        if data.is_empty() {
            return 0;
        }
        let local = libc::iovec { iov_base: data.as_ptr() as *mut _, iov_len: data.len() };
        let remote = libc::iovec { iov_base: addr as *mut _, iov_len: data.len() };
        // SAFETY: both iovecs describe one range each; the local one is the caller's buffer, only read by the kernel;
        // the remote range is written by the kernel, which fails with a short count or an error for memory that is
        // not mapped writable.
        let n = unsafe { libc::process_vm_writev(libc::getpid(), &local, 1, &remote, 1, 0) };
        if n >= 0 {
            return n as usize;
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if errno != libc::EPERM && errno != libc::ENOSYS && errno != libc::EACCES {
            return 0;
        }
        use std::os::unix::fs::FileExt;
        static MEM: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
        let Some(f) = MEM.get_or_init(|| std::fs::OpenOptions::new().write(true).open("/proc/self/mem").ok()) else { return 0 };
        f.write_at(data, addr).unwrap_or(0)
    }
}

/// What the copy stage did (all counts are of slots, 64 KiB each).
#[derive(Clone, Copy, Debug, Default)]
#[cfg_attr(test, derive(PartialEq, Eq))]
pub struct StageStats {
    /// Slots staged: named by a call and not yet staged in the submission.
    pub slots: u64,
    /// Slots whose title bytes were read.
    pub read: u64,
    /// Of them, equal to the last copy (nothing written).
    pub unchanged: u64,
    /// Written into a pool page.
    pub copied: u64,
    /// All zero with no pool page (shown, not given memory).
    pub zero_skipped: u64,
    /// Readable only in part (the unreadable 4 KiB pieces are zero).
    pub partial: u64,
    /// Not readable at all (left unbound).
    pub unreadable: u64,
    /// Slots that could not get a pool page.
    pub pool_full: u64,
    /// Nanoseconds spent staging.
    pub ns: u64,
    /// Slots read that an earlier submission of the same present had read (and could read).
    pub reread: u64,
    /// Of them, slots whose title bytes differed from that read while they showed the same page: what once-per-present
    /// staging would have served stale for the rest of the present.
    pub reread_changed: u64,
    /// Slots not read because of `TESSERA_STAGE_PER=present`.
    pub served: u64,
}

struct LiveMem {
    src: Box<dyn TitleSource>,
    cpu_epoch: Cell<u64>,
    /// Per slot: the epoch it was staged in, the present it was read in, its page and the hash of the title bytes of the last copy.
    seen: RefCell<crate::staged::SeenTable>,
    /// Which sites stage once per present (`TESSERA_STAGE_PER`).
    per: crate::staged::StagePer,
    scratch: RefCell<crate::readhash::AlignedBuf>,
    batch_reads: RefCell<Vec<crate::readhash::SlotRead>>,
    plan: crate::readhash::Plan,
    stats: Cell<StageStats>,
    /// The skip of quiet slots (`crate::skip`; off unless the environment turns it on).
    skip: RefCell<crate::skip::SkipFilter>,
}

impl LiveMem {
    fn new(src: Box<dyn TitleSource>) -> Self {
        Self {
            src,
            cpu_epoch: Cell::new(0),
            seen: RefCell::new(crate::staged::SeenTable::new(std::env::var("TESSERA_STAGE_COVER").map_or(true, |v| v != "0"))),
            per: crate::staged::StagePer::from_env(),
            scratch: RefCell::new(crate::readhash::AlignedBuf::new()),
            batch_reads: RefCell::new(Vec::new()),
            plan: crate::readhash::Plan::from_env(),
            stats: Cell::new(StageStats::default()),
            skip: RefCell::new(crate::skip::SkipFilter::new(crate::skip::SkipConfig::from_env())),
        }
    }
}

/// Slots read with one call.
const STAGE_RUN: usize = 64;

/// How much of a 64 KiB slot could be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readable {
    /// None of it.
    No,
    /// Some 4 KiB pieces (the unreadable ones are zero in the buffer).
    Partly,
    /// All of it.
    Whole,
}

/// Reads `buf.len() / 64 KiB` slots from title address `base` into `buf` and says for each how much could be read:
/// one call for the whole run, then 4 KiB pieces for the slots after the first fault.
pub fn read_slots(src: &dyn TitleSource, base: u64, buf: &mut [u8]) -> Vec<Readable> {
    let page = PAGE as usize;
    let n = buf.len() / page;
    let got = src.read(base, buf);
    let whole = got / page;
    (0..n)
        .map(|k| {
            if k < whole {
                return Readable::Whole;
            }
            let at = base + k as u64 * PAGE;
            let mut ok = 0;
            for (p, piece) in buf[k * page..(k + 1) * page].chunks_mut(4096).enumerate() {
                if src.read(at + p as u64 * 4096, piece) == piece.len() {
                    ok += 1;
                } else {
                    piece.fill(0);
                }
            }
            match ok {
                0 => Readable::No,
                16 => Readable::Whole,
                _ => Readable::Partly,
            }
        })
        .collect()
}

/// Reads `out.len()` bytes of title memory at `addr` with no copy stage in between (the movie-plane path, `textures.rs`): one
/// bulk read, then 4 KiB pieces after the first fault, as [`read_slots`] does. A piece that cannot be read is zero in `out`
/// (the copy stage leaves such a slot unmapped, which reads as zero on the GPU). Returns the bytes that were read.
pub fn read_pieces(src: &dyn TitleSource, addr: u64, out: &mut [u8]) -> usize {
    let got = src.read(addr, out).min(out.len());
    let mut ok = got;
    let mut at = got;
    while at < out.len() {
        let page_end = ((addr + at as u64) / 4096 + 1) * 4096;
        let end = ((page_end - addr) as usize).min(out.len());
        let piece = &mut out[at..end];
        if src.read(addr + at as u64, piece) == piece.len() {
            ok += piece.len();
        } else {
            piece.fill(0);
        }
        at = end;
    }
    ok
}

/// What the copy stage does with a slot it has read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageAction {
    /// The title bytes are the ones of the last copy and the slot is shown: nothing to do.
    Unchanged,
    /// All zero, and the slot has no pool page: show it without one (it reads zero on the GPU).
    ZeroSkip,
    /// Write the bytes into the slot's pool page.
    Copy,
}

/// The decision of the copy stage (`prev` is the hash of the last copy, 0 for none).
pub fn stage_decision(prev: u64, hash: u64, zero: bool, shown: bool, real: bool) -> StageAction {
    if prev == hash && shown {
        StageAction::Unchanged
    } else if zero && !real {
        StageAction::ZeroSkip
    } else {
        StageAction::Copy
    }
}

/// A 64-bit hash of `b` (a multiple of 32 bytes) and whether every byte is zero. Not cryptographic: a changed page is
/// missed with a chance of about 2^-64.
pub(crate) fn page_hash(b: &[u8]) -> (u64, bool) {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut h = [0x243f_6a88_85a3_08d3u64, 0x1319_8a2e_0370_7344, 0xa409_3822_299f_31d0, 0x082e_fa98_ec4e_6c89];
    let mut or = 0u64;
    for c in b.as_chunks::<32>().0 {
        for (i, h) in h.iter_mut().enumerate() {
            let w = u64::from_le_bytes([c[8 * i], c[8 * i + 1], c[8 * i + 2], c[8 * i + 3], c[8 * i + 4], c[8 * i + 5], c[8 * i + 6], c[8 * i + 7]]);
            or |= w;
            *h = (*h ^ w).wrapping_mul(K).rotate_left(31);
        }
    }
    let mut x = 0u64;
    for v in h {
        x = (x ^ v).wrapping_mul(K).rotate_left(27);
    }
    // 0 means "no copy yet" in the table, so a page that hashes to 0 is nudged.
    (x | 1, or == 0)
}

/// Sets the bit of `slot`; false when it was set already.
fn declare_slot(bits: &mut [u64], slot: usize) -> bool {
    let was = bits[slot / 64] >> (slot % 64) & 1 != 0;
    bits[slot / 64] |= 1 << (slot % 64);
    !was
}

/// The class of a page shown at the slots `shown`: S when the pool has no class V or when any slot lies in a range of
/// `s_ranges` (sorted (first, count), from [`World::set_cpu_read_ranges`]) or has its bit set in `cpu_bits` (from
/// [`World::add_cpu_read_range`]); otherwise V.
fn decide_class(v_bytes: u64, shown: Option<&[u32]>, s_ranges: &[(u32, u32)], cpu_bits: &[u64]) -> PageClass {
    if v_bytes == 0 {
        return PageClass::S;
    }
    let in_s = |slot: u32| {
        let i = s_ranges.partition_point(|r| r.0 <= slot);
        i > 0 && slot < s_ranges[i - 1].0 + s_ranges[i - 1].1 || s_ranges[..i.saturating_sub(1)].iter().rev().take(64).any(|r| slot < r.0 + r.1)
    };
    let declared = |slot: u32| cpu_bits.get(slot as usize / 64).is_some_and(|w| w >> (slot % 64) & 1 != 0);
    match shown {
        Some(v) if v.iter().any(|&s| in_s(s) || declared(s)) => PageClass::S,
        _ => PageClass::V,
    }
}

impl World {
    /// Builds the pool and the address ranges. The pool is sized by `plan`, not by the trace: pages get
    /// pool memory only when data arrives for them or the GPU writes them. `title_base` and `span` are
    /// the title range the mirror covers.
    pub fn new(gpu: Arc<tessera_pool::Gpu>, plan: PoolPlan, title_base: u64, span: u64, force_offset: bool) -> Result<World, RenderError> {
        Self::make(gpu, plan, title_base, span, force_offset, None)
    }

    /// A world for the live link: the title range is reserved at any free place and filled by the copy stage from `src`
    /// (see the module documentation).
    pub fn new_live(gpu: Arc<tessera_pool::Gpu>, plan: PoolPlan, title_base: u64, span: u64, src: Box<dyn TitleSource>) -> Result<World, RenderError> {
        Self::make(gpu, plan, title_base, span, true, Some(LiveMem::new(src)))
    }

    fn make(gpu: Arc<tessera_pool::Gpu>, plan: PoolPlan, title_base: u64, span: u64, force_offset: bool, live: Option<LiveMem>) -> Result<World, RenderError> {
        let space = AddrSpace::reserve(title_base, span, force_offset)?;
        let backing = Backing::reserve(plan)?;
        let cfg = tessera_pool::PoolConfig { s_bytes: plan.s_bytes, v_bytes: plan.v_bytes, chunk_bytes: 0, mirror_base: space.host_base, mirror_span: space.span, mirror_no_residency: false };
        let pool = Arc::new(Pool::with_gpu_options(gpu.clone(), &cfg, &tessera_pool::MirrorOptions::recommended()).map_err(|e| RenderError::Memory(format!("pool: {e}")))?);
        let mirror_bda = Self::mirror_bda(&gpu, &pool, &space)?;
        Ok(Self::assemble(pool, space, backing, plan, live, mirror_bda))
    }

    /// A live world over the bridge's existing pool. Its mirror must cover the title's entire live range.
    pub fn with_pool(pool: Arc<Pool>, plan: PoolPlan, title_base: u64, span: u64, src: Box<dyn TitleSource>) -> Result<World, RenderError> {
        let gpu = pool.gpu().clone();
        Self::shared_world(pool, plan, title_base, span, src, |pool, space| Self::mirror_bda(&gpu, pool, space))
    }

    fn shared_world(pool: Arc<Pool>, plan: PoolPlan, title_base: u64, span: u64, src: Box<dyn TitleSource>, bda: impl FnOnce(&Pool, &AddrSpace) -> Result<u64, RenderError>) -> Result<World, RenderError> {
        let Some((mb, ms)) = pool.mirror_range() else { return Err(RenderError::Memory("the shared pool has no sparse mirror".into())) };
        let span = span.max(PAGE).div_ceil(PAGE).checked_mul(PAGE).ok_or_else(|| RenderError::Memory("the live title span overflows when rounded to pages".into()))?;
        if !(title_base.is_multiple_of(PAGE) && title_base >= mb && title_base.checked_add(span).is_some_and(|e| e <= mb + ms)) {
            return Err(RenderError::Memory(format!("title range {title_base:#x}+{span:#x} is not inside the pool's mirror {mb:#x}+{ms:#x}")));
        }
        let space = AddrSpace::shared(title_base, span);
        let backing = Backing::reserve(plan)?;
        let mirror_bda = bda(&pool, &space)?;
        pool.enable_shared_mirror();
        Ok(Self::assemble(pool, space, backing, plan, Some(LiveMem::new(src)), mirror_bda))
    }

    fn mirror_bda(gpu: &tessera_pool::Gpu, pool: &Pool, space: &AddrSpace) -> Result<u64, RenderError> {
        if let Some(why) = pool.mirror_fallback() {
            return Err(RenderError::Memory(format!("the pool has no sparse mirror ({why}); the plain-chunk-buffer fallback is not wired into the renderer yet")));
        }
        if !gpu.buffer_device_address {
            return Err(RenderError::Memory("the device has no bufferDeviceAddress feature enabled, so the mirror's address cannot be asked".into()));
        }
        let (mbuf, offset) = pool.gpu_view(space.host_base, PAGE).map_err(|e| RenderError::Memory(format!("mirror: {e}")))?;
        // SAFETY: the buffer is live, was created with SHADER_DEVICE_ADDRESS usage (the pool adds it when the device
        // feature is enabled, checked above) and its memory was allocated with the device-address flag.
        let mirror_bda = unsafe { gpu.device.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(mbuf)) } + offset;
        if std::env::var_os("TESSERA_ADDRS").is_some() {
            eprintln!("tessera: mirror buffer device address {mirror_bda:#x} covers title {:#x}..{:#x} (host base {:#x}, exact {})", space.title_base, space.title_base + space.span, space.host_base, space.exact);
        }
        Ok(mirror_bda)
    }

    fn assemble(pool: Arc<Pool>, space: AddrSpace, backing: Backing, plan: PoolPlan, live: Option<LiveMem>, mirror_bda: u64) -> World {
        let nslots = (space.span / PAGE) as usize;
        let st = St {
            pages: HashMap::new(),
            slots: vec![0u32; nslots],
            shown_at: HashMap::new(),
            next_backing: 0,
            named: vec![0u64; nslots.div_ceil(64)],
            s_ranges: Vec::new(),
            cpu_bits: vec![0u64; nslots.div_ceil(64)],
            stats: MemoryStats::default(),
        };
        World { pool, space, backing, plan, st: RefCell::new(st), mirror_bda, live, v_reads: Cell::new((0, 0)), declared_late_v: Cell::new(0) }
    }

    /// True in live mode.
    pub fn is_live(&self) -> bool {
        self.live.is_some()
    }

    /// Starts a submission: slots named from now on are staged again (live mode).
    pub fn begin_submission(&self) {
        if let Some(l) = &self.live {
            l.seen.borrow_mut().begin_submission();
            crate::tee::submission(self);
        }
    }

    /// Starts a present (live mode): the once-per-present rule and the texture refresh budget count from here.
    pub fn begin_present(&self) {
        if let Some(l) = &self.live {
            l.seen.borrow_mut().begin_present();
        }
    }

    /// The present generation (0 outside live mode).
    pub fn present_gen(&self) -> u32 {
        self.live.as_ref().map_or(0, |l| l.seen.borrow().present_gen())
    }

    /// The renderer wrote `[a, a + len)` itself (a memory write or buffer copy it recorded): the slots are read again at the next
    /// staging whatever `TESSERA_STAGE_PER` says, and their stamp ([`World::slot_stamp`]) changes.
    pub fn note_renderer_write(&self, a: u64, len: u64) {
        let Some(l) = &self.live else { return };
        if let (true, Some(first), Some(last)) = (len > 0, self.slot_of(a), self.slot_of(a.wrapping_add(len.max(1) - 1))) {
            l.seen.borrow_mut().invalidate(first, last);
        }
    }

    /// A value that is equal at two calls only when the CPU-visible bytes of the slot of title address `a` cannot have changed
    /// between them: the page it shows and the count of changes the copy stage and the renderer's own writes made. `None`
    /// outside private live mode and for a page shown at more than one slot (a change through the other slot would not show here).
    pub fn slot_stamp(&self, a: u64) -> Option<u64> {
        if !self.space.owned {
            return None;
        }
        let l = self.live.as_ref()?;
        let si = self.slot_of(a)?;
        let st = self.st.borrow();
        let id = *st.slots.get(si)?;
        if id != 0 && st.shown_at.get(&(id - 1)).is_some_and(|v| v.len() > 1) {
            return None;
        }
        Some(u64::from(l.seen.borrow().get(si).ver) << 32 | u64::from(id))
    }

    /// What the copy stage has done so far.
    pub fn stage_stats(&self) -> StageStats {
        self.live.as_ref().map_or_else(StageStats::default, |l| l.stats.get())
    }

    /// What the skip of quiet slots has counted, and its first wrong skips in check mode (empty counters when it is off).
    pub fn skip_stats(&self) -> (crate::skip::SkipConfig, crate::skip::SkipStats, Vec<u32>) {
        self.live.as_ref().map_or_else(|| (Default::default(), Default::default(), Vec::new()), |l| {
            let f = l.skip.borrow();
            (f.config(), f.stats(), f.first_wrong.clone())
        })
    }

    /// What the pool holds for `[a, a + len)` without staging anything (diagnostics): slots in the range, slots showing a page,
    /// slots with a pool page that holds bytes, slots staged in this submission (live mode), and how many of the first
    /// 256 KiB of the range are non-zero bytes (counted in 8-byte words).
    pub fn probe(&self, a: u64, len: u64) -> RangeProbe {
        let mut out = RangeProbe::default();
        if len == 0 || !self.space.contains(a, len) {
            out.outside = true;
            return out;
        }
        let (Some(first), Some(last)) = (self.slot_of(a), self.slot_of(a + len - 1)) else {
            out.outside = true;
            return out;
        };
        self.with_mappings(|page_at| {
            let st = self.st.borrow();
            let live = self.live.as_ref().map(|l| l.seen.borrow());
            for s in first..=last {
                let pooled = page_at(self.slot_address(s)).is_some();
                out.slots += 1;
                out.shown += u64::from(pooled || st.slots[s] != 0);
                out.real += u64::from(pooled || Self::real_page(&st, s).is_some());
                out.staged += u64::from(!pooled && live.as_ref().is_some_and(|seen| seen.staged(s)));
            }
            self.parts_unstaged(&st, a, len.min(256 << 10), page_at, |_, _, bytes| {
                if let Some(bytes) = bytes {
                    out.nonzero_words += bytes.as_chunks::<8>().0.iter().filter(|w| w.iter().any(|b| *b != 0)).count() as u64;
                }
            });
        });
        out
    }

    /// Brings the slots of `[a, a + len)` up to date with title memory, once per submission (live mode; no effect
    /// otherwise).
    pub fn stage(&self, a: u64, len: u64) {
        let Some(l) = &self.live else { return };
        if len == 0 || !self.space.contains(a, len) {
            return;
        }
        let (Some(first), Some(last)) = (self.slot_of(a), self.slot_of(a + len - 1)) else { return };
        if self.space.owned {
            self.stage_copy_range(l, first, last);
            return;
        }
        loop {
            let (epoch, ranges) = self.pool.with_cpu_mapping_changes(l.cpu_epoch.get(), |epoch, changes, page_at| {
                if l.cpu_epoch.replace(epoch) != epoch {
                    let mut seen = l.seen.borrow_mut();
                    let mut skip = l.skip.borrow_mut();
                    let base_slot = self.space.title_base / PAGE;
                    let end_slot = base_slot + self.space.span / PAGE;
                    let mut invalidate = |slots: std::ops::Range<u64>| {
                        let start = slots.start.max(base_slot);
                        let end = slots.end.min(end_slot);
                        if start < end {
                            let local = (start - base_slot) as usize..(end - base_slot) as usize;
                            seen.mappings_changed(local.clone());
                            skip.mappings_changed(local);
                        }
                    };
                    match changes {
                        Some(ranges) => ranges.for_each(invalidate),
                        None => invalidate(base_slot..end_slot),
                    }
                }
                let mut ranges: Vec<(usize, usize)> = Vec::new();
                for s in first..=last {
                    if page_at(self.slot_address(s)).is_none() {
                        if let Some((_, end)) = ranges.last_mut()
                            && *end + 1 == s
                        {
                            *end = s;
                        } else {
                            ranges.push((s, s));
                        }
                    }
                }
                (epoch, ranges)
            });
            if ranges.into_iter().all(|(lo, hi)| self.stage_copy_range(l, lo, hi))
                && self.pool.with_cpu_mappings(|current, _| current == epoch)
            {
                return;
            }
        }
    }

    fn stage_copy_range(&self, l: &LiveMem, first: usize, last: usize) -> bool {
        if l.seen.borrow().covered(first, last) {
            // Every slot of the range was staged in this submission already.
            return true;
        }
        let epoch = l.seen.borrow().epoch();
        let t = std::time::Instant::now();
        if l.skip.borrow().config().skip {
            // Quiet slots are counted as staged in this submission without being read.
            for s in first..=last {
                if !l.seen.borrow().staged(s) && l.skip.borrow_mut().skip(s, epoch, self.slot_id(s)) {
                    l.seen.borrow_mut().mark_staged(s);
                }
            }
        }
        let per = l.per.any() && l.per.applies(crate::sites::current());
        let shared = if l.plan.threads > 1 { l.src.as_sync() } else { None };
        let id_of = |x| self.slot_id(x);
        let mut served = 0u64;
        let mut s = first;
        loop {
            let run = l.seen.borrow_mut().next_run(s, last, STAGE_RUN, per, &id_of, &mut served);
            let Some((a, b)) = run else { break };
            // Batch whole runs so each worker can handle up to one full run per scope. Only next_run
            // marks a slot as served, even if a later fence wait aborts staging.
            let mut end = b;
            if shared.is_some() && b - a + 1 == STAGE_RUN {
                let limit = last.min(a + STAGE_RUN * l.plan.threads - 1);
                if limit - b >= STAGE_RUN {
                    let ready = l.seen.borrow().read_prefix(b + 1..limit + 1, per, &id_of);
                    end += ready / STAGE_RUN * STAGE_RUN;
                }
            }
            if !self.stage_run(l, a, end, epoch, shared) {
                return false;
            }
            s = end + 1;
        }
        l.seen.borrow_mut().mark_covered(first, last);
        let mut st = l.stats.get();
        st.ns += t.elapsed().as_nanos() as u64;
        st.served += served;
        l.stats.set(st);
        true
    }

    /// [`World::stage`] with the figures of the call added to the current site of [`crate::sites`] (the slots named, the slots
    /// read, the slots found changed, the time). Nothing else differs.
    fn stage_site(&self, a: u64, len: u64) {
        let Some(l) = &self.live else { return };
        let before = l.stats.get();
        self.stage(a, len);
        let after = l.stats.get();
        let asked = match (len, self.slot_of(a), self.slot_of(a.wrapping_add(len.max(1) - 1))) {
            (0, ..) | (_, None, _) | (_, _, None) => 0,
            (_, Some(f), Some(e)) => (e + 1).saturating_sub(f) as u64,
        };
        let read = after.read - before.read;
        crate::sites::note(asked, read, read - (after.unchanged - before.unchanged), after.ns - before.ns, after.reread - before.reread, after.reread_changed - before.reread_changed);
    }

    fn stage_run(&self, l: &LiveMem, first: usize, last: usize, epoch: u32, shared: Option<&(dyn TitleSource + Sync)>) -> bool {
        let n = last - first + 1;
        let mut scratch = l.scratch.borrow_mut();
        scratch.resize(n * PAGE as usize);
        let empty = crate::readhash::SlotRead { how: Readable::No, hash: 0, zero: true };
        let mut single = [empty; STAGE_RUN];
        let mut batch;
        let reads = if n <= STAGE_RUN {
            &mut single[..n]
        } else {
            batch = l.batch_reads.borrow_mut();
            batch.resize(n, empty);
            &mut batch[..]
        };
        let plan = if n > STAGE_RUN {
            // Each reader keeps the same 64-slot read boundaries as the serial path.
            crate::readhash::Plan { threads: n / STAGE_RUN, ..l.plan }
        } else {
            l.plan
        };
        let mut read = || {
            crate::readhash::read_hash_run(l.src.as_ref(), shared, self.slot_address(first), &mut scratch[..], reads, plan, crate::readhash::slot_hash);
        };
        if self.space.owned {
            read();
        } else if !self.pool.with_cpu_mappings(|current, _| {
            if current != l.cpu_epoch.get() {
                return false;
            }
            read();
            true
        }) {
            return false;
        }
        if n <= STAGE_RUN {
            return self.apply_stage_run(l, first, epoch, reads, &scratch);
        }
        // Apply on the renderer thread after the readers join. Publish counters at the same
        // run boundaries as serial staging if a fence wait fails.
        reads.chunks(STAGE_RUN).zip(scratch.chunks(STAGE_RUN * PAGE as usize)).enumerate()
            .all(|(run, (reads, bytes))| self.apply_stage_run(l, first + run * STAGE_RUN, epoch, reads, bytes))
    }

    fn apply_stage_run(&self, l: &LiveMem, first: usize, epoch: u32, reads: &[crate::readhash::SlotRead], scratch: &[u8]) -> bool {
        let mut stats = l.stats.get();
        // Changed slots of the descriptor heap compare are noted for `reachstat` (one relaxed load here per run).
        let watch = crate::reachstat::armed() && crate::sites::current() == crate::sites::Site::DescHeap;
        let tee = crate::tee::armed();
        for (k, &crate::readhash::SlotRead { how, hash: h, zero }) in reads.iter().enumerate() {
            let si = first + k;
            let at = self.space.title_base + si as u64 * PAGE;
            let range = k * PAGE as usize..(k + 1) * PAGE as usize;
            stats.slots += 1;
            if how == Readable::No {
                stats.unreadable += 1;
                if l.skip.borrow().config().active() {
                    l.skip.borrow_mut().read(si, epoch, 0, false, true, false);
                }
                if self.slot_shown(si) {
                    if crate::submit::settle_before_hazard(crate::periodic::SettleSite::StageWrite).is_err() { return false; }
                    self.unmap(at, 1);
                    if tee { crate::tee::unmapped(at); }
                }
                l.seen.borrow_mut().record(si, 0, 0, true);
                continue;
            }
            stats.read += 1;
            stats.partial += u64::from(how == Readable::Partly);
            let (prev, earlier) = l.seen.borrow().before_read(si);
            let id_before = self.slot_id(si);
            if let Some(then) = earlier {
                stats.reread += 1;
                stats.reread_changed += u64::from(then == id_before && prev != h);
            }
            if l.skip.borrow().config().active() {
                let mut f = l.skip.borrow_mut();
                let would = f.would_skip(si, epoch, id_before);
                f.read(si, epoch, id_before, true, prev != h, would);
            }
            let mut stored = h;
            let mut changed = true;
            match stage_decision(prev, h, zero, self.slot_shown(si), self.slot_real(si)) {
                StageAction::Unchanged => {
                    stats.unchanged += 1;
                    changed = false;
                    if tee { crate::tee::unchanged(at, &scratch[range.clone()]); }
                }
                action => {
                    if crate::submit::settle_before_hazard(crate::periodic::SettleSite::StageWrite).is_err() { return false; }
                    if self.ensure_slot_shown(si).is_err() {
                        stats.pool_full += 1;
                    } else if action == StageAction::ZeroSkip {
                        stats.zero_skipped += 1;
                        if tee { crate::tee::copied(at, None); }
                    } else if self.write(at, &scratch[range.clone()]) {
                        stats.copied += 1;
                        if tee { crate::tee::copied(at, Some(&scratch[range])); }
                    } else {
                        stats.pool_full += 1;
                        stored = 0;
                    }
                }
            }
            if watch && changed {
                crate::reachstat::note_changed(at, earlier.is_some_and(|then| then == id_before && prev != h));
            }
            l.seen.borrow_mut().record(si, self.slot_id(si), stored, changed);
        }
        l.stats.set(stats);
        true
    }

    /// The page id plus one that slot `si` shows (0 for none).
    fn slot_id(&self, si: usize) -> u32 {
        self.st.borrow().slots.get(si).copied().unwrap_or(0)
    }

    fn slot_shown(&self, si: usize) -> bool {
        self.st.borrow().slots.get(si).is_some_and(|&v| v != 0)
    }

    fn slot_real(&self, si: usize) -> bool {
        Self::real_page(&self.st.borrow(), si).is_some()
    }

    fn real_page(st: &St, si: usize) -> Option<(PageClass, PageIndex, u32)> {
        let id = st.slots[si].checked_sub(1)?;
        match *st.pages.get(&id)? {
            Page::Real { class, p, backing } => Some((class, p, backing)),
            Page::Virtual => None,
        }
    }

    /// Slot `si` shows the page id `si + 1` (allocated if it was not).
    fn ensure_slot_shown(&self, si: usize) -> Result<(), RenderError> {
        let id = si as u32 + 1;
        if self.slot_shown(si) {
            return Ok(());
        }
        let known = self.st.borrow().pages.contains_key(&id);
        if !known {
            self.alloc_ids(id, 1)?;
        }
        self.map_slot(si, id)
    }

    /// The counters.
    pub fn stats(&self) -> MemoryStats {
        self.st.borrow().stats
    }

    /// Adds to a counter under the world's borrow (for the replay's timers).
    pub fn with_stats(&self, f: impl FnOnce(&mut MemoryStats)) {
        f(&mut self.st.borrow_mut().stats);
    }

    /// The plan the pool was made with.
    pub fn plan(&self) -> PoolPlan {
        self.plan
    }

    /// True when pages are split between classes.
    pub fn mixed(&self) -> bool {
        self.plan.v_bytes > 0
    }

    /// Declares the title ranges the renderer reads with the CPU (descriptor heaps, texture memory).
    /// In a mixed pool a page shown in one of them is class S, any other is class V.
    pub fn set_cpu_read_ranges(&self, ranges: &[(u64, u64)]) {
        let mut st = self.st.borrow_mut();
        st.s_ranges.clear();
        for &(a, len) in ranges {
            if len == 0 {
                continue;
            }
            let (Some(first), Some(last)) = (self.slot_of(a), self.slot_of(a + len - 1)) else { continue };
            st.s_ranges.push((first as u32, (last - first + 1) as u32));
        }
        st.s_ranges.sort_unstable();
    }

    /// Declares one more title range the renderer reads with the CPU (live mode: a heap or texture whose object was just
    /// made). Pages first staged after this call that show a slot of the range are class S. Pages that are real in class V
    /// already stay there and are counted in [`ClassCounters::declared_late_v_pages`]. Does nothing in a pool without class V.
    pub fn add_cpu_read_range(&self, a: u64, len: u64) {
        if self.plan.v_bytes == 0 || len == 0 {
            return;
        }
        let (Some(first), Some(last)) = (self.slot_of(a), self.slot_of(a + len - 1)) else { return };
        let mut st = self.st.borrow_mut();
        let mut late = 0;
        for s in first..=last {
            if !declare_slot(&mut st.cpu_bits, s) {
                continue;
            }
            if st.slots[s] != 0 && matches!(st.pages.get(&(st.slots[s] - 1)), Some(Page::Real { class: PageClass::V, .. })) {
                late += 1;
            }
        }
        self.declared_late_v.set(self.declared_late_v.get() + late);
    }

    /// The class counters.
    pub fn class_counters(&self) -> ClassCounters {
        let st = self.st.borrow();
        let (v_read_calls, v_read_bytes) = self.v_reads.get();
        ClassCounters { pages_s: st.stats.real_pages[PageClass::S.index()], pages_v: st.stats.real_pages[PageClass::V.index()], v_read_calls, v_read_bytes, declared_late_v_pages: self.declared_late_v.get() }
    }

    /// Bytes of `[a, a + len)` that lie on real class V pages.
    fn v_bytes_in(&self, st: &St, a: u64, len: u64) -> u64 {
        let mut n = 0;
        let mut at = a;
        let end = a + len;
        while at < end {
            let to = (((at / PAGE) + 1) * PAGE).min(end);
            if let Some(si) = self.slot_of(at)
                && st.slots[si] != 0
                && matches!(st.pages.get(&(st.slots[si] - 1)), Some(Page::Real { class: PageClass::V, .. }))
            {
                n += to - at;
            }
            at = to;
        }
        n
    }

    /// Counts a CPU read of `[a, a + len)` when it touches class V pages. Costs nothing in a pool without class V.
    fn note_cpu_read(&self, st: &St, a: u64, len: u64) {
        if self.plan.v_bytes == 0 {
            return;
        }
        let n = self.v_bytes_in(st, a, len);
        if n > 0 {
            let (c, b) = self.v_reads.get();
            self.v_reads.set((c + 1, b + n));
        }
    }

    fn slot_of(&self, title: u64) -> Option<usize> {
        title.checked_sub(self.space.title_base).map(|o| (o / PAGE) as usize).filter(|&i| i < (self.space.span / PAGE) as usize)
    }

    fn slot_address(&self, si: usize) -> u64 {
        self.space.title_base + si as u64 * PAGE
    }

    fn class_for(&self, st: &St, id: u32) -> PageClass {
        decide_class(self.plan.v_bytes, st.shown_at.get(&id).map(Vec::as_slice), &st.s_ranges, &st.cpu_bits)
    }

    /// Allocates ids `first .. first + count`. They have no pool page until data arrives or the GPU
    /// writes them.
    pub fn alloc_ids(&self, first: u32, count: u32) -> Result<(), RenderError> {
        let mut st = self.st.borrow_mut();
        for id in first..first + count {
            if st.pages.insert(id, Page::Virtual).is_none() {
                st.stats.ids_allocated += 1;
            }
        }
        Ok(())
    }

    /// Frees ids. A page still shown at a title address keeps its pool page until it is unmapped.
    pub fn free_ids(&self, first: u32, count: u32) {
        let mut st = self.st.borrow_mut();
        for id in first..first + count {
            if st.shown_at.get(&id).is_some_and(|v| !v.is_empty()) {
                st.stats.frees_refused += 1;
                continue;
            }
            if let Some(Page::Real { class, p, backing }) = st.pages.remove(&id) {
                // SAFETY: the backing slot is ours.
                let _ = unsafe { self.pool.unmap(self.backing.ptr.add(backing as usize * PAGE as usize), 1, Restore::NoAccess) };
                let _ = self.pool.free_pages(tessera_pool::PageRun { class, first: p, count: 1 });
                st.stats.real_pages[class.index()] = st.stats.real_pages[class.index()].saturating_sub(1);
            }
            st.pages.remove(&id);
        }
    }

    /// Shows the pages `ids` at consecutive slots from title address `address` (id 0 unmaps its slot).
    pub fn map_ids(&self, address: u64, ids: impl Iterator<Item = u32>) -> Result<(), RenderError> {
        for (k, id) in ids.enumerate() {
            self.map_one(address + k as u64 * PAGE, id)?;
        }
        Ok(())
    }

    fn forget_slot(st: &mut St, si: usize) {
        let old = st.slots[si];
        if old != 0 {
            if let Some(v) = st.shown_at.get_mut(&(old - 1)) {
                v.retain(|&s| s as usize != si);
            }
            st.slots[si] = 0;
        }
    }

    /// Shows page `id` at the slot of title address `at`; id 0 unmaps the slot.
    pub fn map_one(&self, at: u64, id: u32) -> Result<(), RenderError> {
        if !self.space.owned {
            return Err(RenderError::Memory("the shared title mappings belong to the pool bridge".into()));
        }
        let Some(si) = self.slot_of(at) else {
            return Err(RenderError::Memory(format!("mapping at {at:#x} is outside the pre-scanned range")));
        };
        if id == 0 {
            self.unmap(at, 1);
            return Ok(());
        }
        self.map_slot(si, id)
    }

    fn map_slot(&self, si: usize, id: u32) -> Result<(), RenderError> {
        let mut st = self.st.borrow_mut();
        let Some(&page) = st.pages.get(&id) else {
            st.stats.maps_of_unknown_pages += 1;
            return Ok(());
        };
        let had = st.slots[si] != 0;
        if st.slots[si] == id + 1 {
            return Ok(());
        }
        Self::forget_slot(&mut st, si);
        if had && self.space.owned {
            self.unmap_host(&mut st, si);
        }
        st.slots[si] = id + 1;
        st.shown_at.entry(id).or_default().push(si as u32);
        st.stats.slots_shown += 1;
        if self.space.owned
            && let Page::Real { class, p, .. } = page
        {
            self.map_host(&mut st, si, class, p)?;
        }
        Ok(())
    }

    fn map_host(&self, st: &mut St, si: usize, class: PageClass, p: PageIndex) -> Result<(), RenderError> {
        debug_assert!(self.space.owned);
        let t = std::time::Instant::now();
        // SAFETY: the slot is inside our reserved range, which nothing else uses.
        unsafe { self.pool.map_pages(class, &[p], self.space.host(self.space.title_base + si as u64 * PAGE) as *mut u8) }.map_err(|e| RenderError::Memory(format!("map at slot {si}: {e}")))?;
        st.stats.pages_mapped += 1;
        st.stats.map_ns += t.elapsed().as_nanos() as u64;
        Ok(())
    }

    fn unmap_host(&self, st: &mut St, si: usize) {
        debug_assert!(self.space.owned);
        let t = std::time::Instant::now();
        // SAFETY: the slot is inside our reserved range.
        let n = unsafe { self.pool.unmap(self.space.host(self.space.title_base + si as u64 * PAGE) as *mut u8, 1, Restore::NoAccess) }.unwrap_or(0);
        st.stats.slots_unmapped += u64::from(n);
        st.stats.map_ns += t.elapsed().as_nanos() as u64;
    }

    /// Unmaps `count` slots from title address `at`.
    pub fn unmap(&self, at: u64, count: u64) {
        let Some(si) = self.slot_of(at) else { return };
        let mut st = self.st.borrow_mut();
        let count = count.min((st.slots.len() - si) as u64) as usize;
        for s in si..si + count {
            if st.slots[s] == 0 {
                continue;
            }
            let id = st.slots[s] - 1;
            let page = st.pages.get(&id).copied();
            Self::forget_slot(&mut st, s);
            if let Some(Page::Real { class, p, .. }) = page {
                if self.space.owned {
                    self.unmap_host(&mut st, s);
                } else {
                    self.pool.clear_staged_bind(self.slot_address(s), class, p);
                }
            }
        }
    }

    /// The page id shown at title address `a`, if any.
    pub fn id_at(&self, a: u64) -> Option<u32> {
        let st = self.st.borrow();
        st.slots[self.slot_of(a)?].checked_sub(1)
    }

    /// Gives page `id` a pool page if it has none, and shows it at every slot that shows it.
    fn make_real(&self, st: &mut St, id: u32) -> Result<(), RenderError> {
        match st.pages.get(&id) {
            Some(Page::Real { .. }) => return Ok(()),
            None => return Err(RenderError::Memory(format!("page id {id:#x} was never allocated"))),
            Some(Page::Virtual) => {}
        }
        crate::submit::settle_before_hazard(crate::periodic::SettleSite::MirrorWrite)?;
        let mut class = self.class_for(st, id);
        let t = std::time::Instant::now();
        let first_try = self.pool.alloc_pages(class, 1);
        // Live mode: a full class V falls back to class S (the page is read uncached either way if it must be read; S is slower
        // for the GPU, not wrong).
        let first_try = match first_try {
            Err(_) if self.live.is_some() && class == PageClass::V => {
                class = PageClass::S;
                self.pool.alloc_pages(class, 1)
            }
            r => r,
        };
        if st.next_backing as u64 >= (self.backing.len as u64 / PAGE) {
            return Err(RenderError::Memory("more real pages than the backing range holds".into()));
        }
        let run = first_try.map_err(|e| RenderError::Memory(format!("allocating a page in class {class:?}: {e} (the pool plan holds {} + {} bytes; raise it with --pool-gib)", self.plan.s_bytes, self.plan.v_bytes)))?;
        st.stats.alloc_ns += t.elapsed().as_nanos() as u64;
        let p = run.first;
        let at = st.next_backing;
        let t = std::time::Instant::now();
        // SAFETY: the backing range is ours and `at` is inside it; no one else maps there.
        if let Err(e) = unsafe { self.pool.map_pages(class, &[p], self.backing.ptr.add(at as usize * PAGE as usize)) } {
            let _ = self.pool.free_pages(run);
            return Err(RenderError::Memory(format!("backing view: {e}")));
        }
        st.next_backing += 1;
        st.stats.map_ns += t.elapsed().as_nanos() as u64;
        st.pages.insert(id, Page::Real { class, p, backing: at });
        st.stats.real_pages[class.index()] += 1;
        if self.space.owned {
            let slots = st.shown_at.get(&id).cloned().unwrap_or_default();
            for s in slots {
                self.map_host(st, s as usize, class, p)?;
            }
        } else {
            // A materialized virtual page is zero even if the bridge previously used this allocation.
            // SAFETY: the new page is ours and the backing alias covers one full page.
            unsafe { self.backing.ptr.add(at as usize * PAGE as usize).write_bytes(0, PAGE as usize) };
        }
        Ok(())
    }

    /// Plans the pool pages for the ids of an incoming epoch: pages are handed out in the order of the
    /// lowest title address each is shown at, so runs that are adjacent in the title are adjacent in the
    /// pool and their sparse binds merge. Ids shown nowhere come last.
    pub fn plan_ids(&self, ids: &[u32]) -> Result<(), RenderError> {
        let mut st = self.st.borrow_mut();
        let mut order: Vec<(u32, u32)> = ids.iter().map(|&id| (st.shown_at.get(&id).and_then(|v| v.iter().min().copied()).unwrap_or(u32::MAX), id)).collect();
        order.sort_unstable();
        order.dedup();
        for (_, id) in order {
            if matches!(st.pages.get(&id), Some(Page::Virtual)) {
                self.make_real(&mut st, id)?;
                st.stats.ids_real_from_data += 1;
            }
        }
        Ok(())
    }

    /// Gives the pages shown in `[a, a + len)` that have no pool page one (zero filled), so that the GPU
    /// can write them. Returns how many it made.
    pub fn materialize(&self, a: u64, len: u64) -> Result<u32, RenderError> {
        if len == 0 || !self.space.contains(a, len) {
            return Ok(0);
        }
        let (Some(first), Some(last)) = (self.slot_of(a), self.slot_of(a + len - 1)) else { return Ok(0) };
        let ids = self.with_staged_mappings(a, len, |page_at| {
            let st = self.st.borrow();
            (first..=last).filter_map(|s| {
                let id = st.slots[s].checked_sub(1)?;
                (matches!(st.pages.get(&id), Some(Page::Virtual)) && page_at(self.slot_address(s)).is_none()).then_some(id)
            }).collect::<Vec<_>>()
        });
        let mut st = self.st.borrow_mut();
        let mut n = 0;
        for id in ids {
            if matches!(st.pages.get(&id), Some(Page::Virtual)) {
                self.make_real(&mut st, id)?;
                st.stats.ids_real_from_writes += 1;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Counts the distinct title pages of `[a, a + len)` that a GPU read or write names, by what they show.
    pub fn note_gpu_range(&self, a: u64, len: u64) {
        if !self.space.contains(a, len.max(1)) {
            return;
        }
        let (Some(first), Some(last)) = (self.slot_of(a), self.slot_of(a + len.max(1) - 1)) else { return };
        let mut st = self.st.borrow_mut();
        self.with_mappings(|page_at| {
            for s in first..=last {
                let (w, b) = (s / 64, s % 64);
                if st.named[w] >> b & 1 != 0 {
                    continue;
                }
                st.named[w] |= 1 << b;
                if page_at(self.slot_address(s)).is_some() || Self::real_page(&st, s).is_some() {
                    st.stats.gpu_named_real += 1;
                } else if st.slots[s] != 0 {
                    st.stats.gpu_named_virtual += 1;
                } else {
                    st.stats.gpu_named_unmapped += 1;
                }
            }
        });
    }

    /// The bytes at `[a, a + len)`, or `None` if any slot is missing or data-less. Private worlds
    /// borrow their contiguous mapping. Shared worlds gather bytes so a title mapping cannot escape
    /// the scope of the lookup that protects it.
    pub fn read(&self, a: u64, len: usize) -> Option<Cow<'_, [u8]>> {
        if len == 0 || !self.space.contains(a, len as u64) {
            return None;
        }
        if !self.space.owned {
            let (bytes, present, total) = self.read_lenient(a, len);
            return (present == total).then_some(Cow::Owned(bytes));
        }
        self.stage_site(a, len as u64);
        let st = self.st.borrow();
        let first = self.slot_of(a)?;
        let last = self.slot_of(a + len as u64 - 1)?;
        if !(first..=last).all(|s| Self::real_page(&st, s).is_some()) {
            return None;
        }
        crate::submit::settle_before_hazard(crate::periodic::SettleSite::MirrorRead).ok()?;
        self.note_cpu_read(&st, a, len as u64);
        // SAFETY: all slots have a mapping in our reservation, as in the replay and private live paths.
        Some(Cow::Borrowed(unsafe { std::slice::from_raw_parts(self.space.host(a) as *const u8, len) }))
    }

    /// Live mode: reads title memory `[a, a + out.len())` directly into `out`. Unreadable pieces
    /// are zero. Copy-only slots use the title source without updating their mirror contents.
    pub fn read_title(&self, a: u64, out: &mut [u8]) -> usize {
        let Some(l) = &self.live else {
            out.fill(0);
            return 0;
        };
        let Some(end) = a.checked_add(out.len() as u64) else {
            out.fill(0);
            return 0;
        };
        if self.space.owned {
            return read_pieces(l.src.as_ref(), a, out);
        }
        self.with_mappings(|page_at| {
            let mut at = a;
            let mut read = 0;
            while at < end {
                let pooled = page_at(at).is_some();
                let mut to = Self::part_end(at, end);
                if !pooled {
                    while to < end && page_at(to).is_none() {
                        to = Self::part_end(to, end);
                    }
                }
                let dst = &mut out[(at - a) as usize..(to - a) as usize];
                if pooled {
                    // SAFETY: the pool table shows a read-write page at this title address, and
                    // the lookup keeps pool map/forget calls out until the load finishes.
                    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, dst.as_mut_ptr(), dst.len()) };
                    read += dst.len();
                } else {
                    read += read_pieces(l.src.as_ref(), at, dst);
                }
                at = to;
            }
            read
        })
    }

    /// True when read-back (`readback.rs`) can land into title memory: a live world with private mappings (copy mode).
    /// A shared world shows the title's own pages to the GPU and needs no landing.
    pub fn readback_ok(&self) -> bool {
        self.live.is_some() && self.space.owned
    }

    /// The bytes of `[a, a + len)` as the GPU-side page holds them, without staging (the copy stage would read the title's
    /// bytes over them). `None` when any slot has no pool page.
    pub fn read_gpu(&self, a: u64, len: u64) -> Option<Vec<u8>> {
        if len == 0 || !self.space.contains(a, len) {
            return None;
        }
        let mut out = vec![0u8; len as usize];
        let mut whole = true;
        self.with_mappings(|page_at| {
            let st = self.st.borrow();
            self.parts_unstaged(&st, a, len, page_at, |off, n, bytes| match bytes {
                Some(b) => out[off as usize..(off + n) as usize].copy_from_slice(b),
                None => whole = false,
            });
        });
        whole.then_some(out)
    }

    /// Stores `data` at title address `a` in the title's own memory (live mode; 0 bytes outside it).
    pub fn write_title(&self, a: u64, data: &[u8]) -> usize {
        self.live.as_ref().map_or(0, |l| l.src.write(a, data))
    }

    /// True when every 64 KiB slot of `[a, a + len)` is mapped, including readable zero slots.
    pub fn fully_shown(&self, a: u64, len: u64) -> bool {
        if len == 0 || !self.space.contains(a, len) {
            return false;
        }
        let (Some(first), Some(last)) = (self.slot_of(a), self.slot_of(a + len - 1)) else { return false };
        self.with_staged_mappings(a, len, |page_at| {
            let st = self.st.borrow();
            (first..=last).all(|s| st.slots[s] != 0 || page_at(self.slot_address(s)).is_some())
        })
    }

    /// Copies the range, filling missing slots with zeros. Returns the bytes, the number of slots
    /// with bytes and the number of slots in the range.
    pub fn read_lenient(&self, a: u64, len: usize) -> (Vec<u8>, u64, u64) {
        let mut out = vec![0u8; len];
        let (mut present, mut total) = (0, 0);
        self.for_each_part(a, len as u64, |off, n, bytes| {
            total += 1;
            if let Some(bytes) = bytes {
                present += 1;
                out[off as usize..(off + n) as usize].copy_from_slice(bytes);
            }
        });
        (out, present, total)
    }

    /// Visits the portion of the range in each slot, borrowing its bytes if present. In a shared
    /// world the pool's mapping lock protects the slices until the callback returns. The callback
    /// must not call into the pool.
    pub fn for_each_part(&self, a: u64, len: u64, f: impl FnMut(u64, u64, Option<&[u8]>)) {
        if len == 0 {
            return;
        }
        self.with_staged_mappings(a, len, |page_at| {
            if crate::submit::settle_before_hazard(crate::periodic::SettleSite::MirrorRead).is_err() { return; }
            let st = self.st.borrow();
            self.note_cpu_read(&st, a, len);
            self.parts_unstaged(&st, a, len, page_at, f);
        });
    }

    fn with_mappings<R>(&self, f: impl FnOnce(&dyn Fn(u64) -> Option<PoolPage>) -> R) -> R {
        if self.space.owned {
            f(&|_| None)
        } else {
            self.pool.with_cpu_mappings(|_, page_at| f(page_at))
        }
    }

    fn with_staged_mappings<R>(&self, a: u64, len: u64, f: impl FnOnce(&dyn Fn(u64) -> Option<PoolPage>) -> R) -> R {
        self.stage_site(a, len);
        let Some(live) = self.live.as_ref().filter(|_| !self.space.owned && self.space.contains(a, len)) else {
            return self.with_mappings(f);
        };
        let mut f = Some(f);
        loop {
            if let Some(result) = self.pool.with_cpu_mappings(|epoch, page_at| {
                (epoch == live.cpu_epoch.get()).then(|| f.take().unwrap()(page_at))
            }) {
                return result;
            }
            self.stage_site(a, len);
        }
    }

    fn part_end(at: u64, end: u64) -> u64 {
        (at / PAGE * PAGE).saturating_add(PAGE).min(end)
    }

    fn parts_unstaged(&self, st: &St, a: u64, len: u64, page_at: &dyn Fn(u64) -> Option<PoolPage>, mut f: impl FnMut(u64, u64, Option<&[u8]>)) {
        let Some(end) = a.checked_add(len) else { return };
        let mut at = a;
        while at < end {
            let to = Self::part_end(at, end);
            let ptr = self.slot_of(at).and_then(|si| {
                if page_at(at).is_some() {
                    Some(at as *const u8)
                } else {
                    let (_, _, backing) = Self::real_page(st, si)?;
                    Some(self.page_ptr(at, backing) as *const u8)
                }
            });
            // SAFETY: the pointer lies in a mapped page and the part ends within it. For a pooled
            // title address the caller holds the pool lock. Private mappings are owned by this world.
            let bytes = ptr.map(|ptr| unsafe { std::slice::from_raw_parts(ptr, (to - at) as usize) });
            f(at - a, to - at, bytes);
            at = to;
        }
    }

    fn page_ptr(&self, a: u64, backing: u32) -> *mut u8 {
        if self.space.owned {
            self.space.host(a) as *mut u8
        } else {
            self.backing.ptr.wrapping_add((u64::from(backing) * PAGE + a % PAGE) as usize)
        }
    }

    /// Writes renderer-owned pages, giving data-less pages a pool page. Returns false if a slot
    /// is missing. In a shared world this updates the private copy only.
    pub fn write(&self, a: u64, data: &[u8]) -> bool {
        if data.is_empty() || !self.space.contains(a, data.len() as u64) {
            return false;
        }
        let end = a + data.len() as u64;
        let (Some(first), Some(last)) = (self.slot_of(a), self.slot_of(end - 1)) else { return false };
        if let Some(l) = &self.live {
            // The copy stage records its own copies after this call, which sets the slot's entry again.
            l.seen.borrow_mut().invalidate(first, last);
        }
        let mut st = self.st.borrow_mut();
        for s in first..=last {
            let Some(id) = st.slots[s].checked_sub(1) else { return false };
            if matches!(st.pages.get(&id), Some(Page::Virtual)) {
                if self.make_real(&mut st, id).is_err() {
                    return false;
                }
                st.stats.ids_real_from_cpu += 1;
            }
        }
        if crate::submit::settle_before_hazard(crate::periodic::SettleSite::MirrorWrite).is_err() { return false; }
        if self.space.owned {
            // SAFETY: the private title mappings are contiguous and every slot now shows a real page.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), self.space.host(a) as *mut u8, data.len()) };
            return true;
        }
        let mut at = a;
        for s in first..=last {
            let Some((_, _, backing)) = Self::real_page(&st, s) else { return false };
            let to = Self::part_end(at, end);
            let src = &data[(at - a) as usize..(to - a) as usize];
            // SAFETY: the page has a CPU mapping at this address and the write ends within it.
            unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), self.page_ptr(at, backing), src.len()) };
            at = to;
        }
        true
    }

    /// Applies the entries of a Pages payload to the backing views.
    pub fn apply_pages(&self, payload: &[u8]) -> Result<(), RenderError> {
        let mut st = self.st.borrow_mut();
        for e in PageEntries::new(payload) {
            let e = e.map_err(|e| RenderError::Trace(format!("pages chunk: {e}")))?;
            let h = e.header;
            match st.pages.get(&h.page) {
                None => {
                    st.stats.entries_for_unknown_pages += 1;
                    continue;
                }
                Some(Page::Virtual) => {
                    self.make_real(&mut st, h.page)?;
                    st.stats.ids_real_from_data += 1;
                }
                Some(Page::Real { .. }) => {}
            }
            let Some(&Page::Real { backing: at, .. }) = st.pages.get(&h.page) else { continue };
            // SAFETY: the backing slot `at` is mapped read-write and 64 KiB long.
            let base = unsafe { self.backing.ptr.add(at as usize * PAGE as usize) };
            let mut data = e.data;
            for piece in 0..16usize {
                if h.mask >> piece & 1 == 0 {
                    continue;
                }
                // SAFETY: `piece * 4096 + 4096` is within the 64 KiB page.
                let dst = unsafe { std::slice::from_raw_parts_mut(base.add(piece * PIECE_BYTES), PIECE_BYTES) };
                if h.flags & PageEntryHeader::ZERO != 0 {
                    dst.fill(0);
                } else {
                    let (now, rest) = data.split_at(PIECE_BYTES);
                    dst.copy_from_slice(now);
                    data = rest;
                    st.stats.bytes_written += PIECE_BYTES as u64;
                }
            }
            st.stats.entries_applied += 1;
        }
        Ok(())
    }

    /// The sparse buffer and offset that show title range `[a, a + len)`. In the pool's lazy mode this
    /// queues the binds the range needs (the caller flushes before the submission).
    pub fn gpu_view(&self, a: u64, len: u64) -> Result<(vk::Buffer, u64), RenderError> {
        self.stage_site(a, len);
        self.bind_range(a, len)
    }

    /// Queues the binds for `[a, a + len)` without asking for a buffer (descriptors, root views).
    pub fn ensure_range(&self, a: u64, len: u64) {
        self.stage_site(a, len);
        self.ensure_unstaged(a, len);
    }

    /// [`World::ensure_range`] that adds the wall nanoseconds of everything but the copy stage (`note_gpu_range` and
    /// `ensure_bound`) to counter `rest`.
    pub fn ensure_range_timed(&self, a: u64, len: u64, rest: crate::periodic::M) {
        self.stage_site(a, len);
        let t = crate::stats::wall_ns();
        self.ensure_unstaged(a, len);
        crate::periodic::add(rest, crate::stats::wall_ns().saturating_sub(t));
    }

    fn ensure_unstaged(&self, a: u64, len: u64) {
        let _ = self.bind_range(a, len);
    }

    fn bind_range(&self, a: u64, len: u64) -> Result<(vk::Buffer, u64), RenderError> {
        if len == 0 || !self.space.contains(a, len) {
            return Err(RenderError::Memory(format!("gpu view {a:#x}+{len:#x} is outside the title range or empty")));
        }
        let err = |e| RenderError::Memory(format!("gpu view {a:#x}+{len:#x}: {e}"));
        if !self.space.owned {
            let l = self.live.as_ref().expect("a shared world is live");
            loop {
                let view = {
                    let st = self.st.borrow();
                    self.pool.gpu_view_shared(a, len, l.cpu_epoch.get(), |at| {
                        let (class, page, _) = Self::real_page(&st, self.slot_of(at)?)?;
                        Some((class, page))
                    }).map_err(err)?
                };
                if let Some(view) = view {
                    self.note_gpu_range(a, len);
                    return Ok(view);
                }
                self.stage_site(a, len);
            }
        }
        self.note_gpu_range(a, len);
        self.pool.gpu_view(self.space.host(a), len).map_err(err)
    }

    /// The device address of title address `a` through the sparse mirror.
    pub fn gpu_address(&self, a: u64) -> u64 {
        self.mirror_bda + (self.space.host(a) - self.space.host_base)
    }

    /// Slots with a pool page and slots shown in all.
    pub fn shown_counts(&self) -> (u64, u64) {
        let st = self.st.borrow();
        let shown = st.slots.iter().filter(|&&v| v != 0).count() as u64;
        let real = st.slots.iter().filter(|&&v| v != 0 && matches!(st.pages.get(&(v - 1)), Some(Page::Real { .. }))).count() as u64;
        (shown, real)
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if self.space.owned {
            // The private pool drops before the address ranges.
            return;
        }
        // Engine drains submissions before dropping the world. The bridge can still own the pool.
        let st = self.st.get_mut();
        for (&id, slots) in &st.shown_at {
            if let Some(Page::Real { class, p, .. }) = st.pages.get(&id).copied() {
                for &s in slots {
                    self.pool.clear_staged_bind(self.space.title_base + u64::from(s) * PAGE, class, p);
                }
            }
        }
        if st.next_backing != 0 {
            let _ = self.pool.forget_ranges(&[(self.backing.ptr as u64, st.next_backing)]);
        }
        for page in st.pages.values() {
            if let Page::Real { class, p, .. } = *page {
                let _ = self.pool.free_pages(tessera_pool::PageRun { class, first: p, count: 1 });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    const TEST_SLOTS: usize = 4;

    struct HybridSource {
        base: u64,
        pooled: Rc<Cell<u8>>,
        values: Rc<Cell<[Option<u8>; TEST_SLOTS]>>,
    }

    impl TitleSource for HybridSource {
        fn read(&self, addr: u64, out: &mut [u8]) -> usize {
            if out.is_empty() {
                return 0;
            }
            let first = ((addr - self.base) / PAGE) as usize;
            let last = ((addr + out.len() as u64 - 1 - self.base) / PAGE) as usize;
            assert!((first..=last).all(|slot| self.pooled.get() & (1 << slot) == 0), "TitleSource was asked for a pooled byte");
            let mut done = 0;
            for slot in first..=last {
                let Some(byte) = self.values.get()[slot] else { break };
                let end = (self.base + (slot as u64 + 1) * PAGE - addr).min(out.len() as u64) as usize;
                out[done..end].fill(byte);
                done = end;
            }
            done
        }
    }

    struct Hybrid {
        world: World,
        title: Backing,
        pooled: Rc<Cell<u8>>,
        values: Rc<Cell<[Option<u8>; TEST_SLOTS]>>,
        overlay: tessera_pool::PageRun,
    }

    impl Hybrid {
        fn new() -> Self {
            let len = TEST_SLOTS * PAGE as usize;
            let ptr = tessera_pool::reserve(len).unwrap();
            let title = Backing { ptr, len };
            // SAFETY: the test owns this reservation and initializes it as normal title memory.
            unsafe {
                assert_eq!(libc::mprotect(ptr.cast(), len, libc::PROT_READ | libc::PROT_WRITE), 0);
                ptr.write_bytes(0xaa, len);
            }
            let base = ptr as u64;
            let pool = Arc::new(Pool::new_cpu_test(base, len as u64, 8));
            let overlay = pool.alloc_pages(PageClass::S, 1).unwrap();
            let pooled = Rc::new(Cell::new(0));
            let values = Rc::new(Cell::new([Some(0x11), Some(0x22), Some(0x33), None]));
            let src = HybridSource { base, pooled: pooled.clone(), values: values.clone() };
            let plan = PoolPlan { s_bytes: 8 * PAGE, v_bytes: 0 };
            let mut world = World::shared_world(pool, plan, base, len as u64, Box::new(src), |_, _| Ok(0)).unwrap();
            let live = world.live.as_mut().unwrap();
            live.per = crate::staged::StagePer::parse(Some("present"), None).0;
            live.seen = RefCell::new(crate::staged::SeenTable::new(true));
            live.skip = RefCell::new(crate::skip::SkipFilter::new(Default::default()));
            Self { world, title, pooled, values, overlay }
        }

        fn slot(&self, slot: usize) -> *mut u8 {
            self.title.ptr.wrapping_add(slot * PAGE as usize)
        }

        fn overlay(&self, slot: usize, value: u8) {
            let at = self.slot(slot);
            // SAFETY: the slot is in the test's reservation.
            unsafe {
                self.world.pool.map_batch(&[tessera_pool::MapRequest { class: self.overlay.class, pages: vec![self.overlay.first], address: at as u64 }]).unwrap();
                at.write_bytes(value, PAGE as usize);
            }
            self.pooled.set(self.pooled.get() | (1 << slot));
        }

        fn restore(&self, slot: usize, value: u8) {
            let at = self.slot(slot);
            // SAFETY: the slot is in the test's reservation.
            unsafe {
                self.world.pool.unmap(at, 1, Restore::ReadWrite).unwrap();
                at.write_bytes(value, PAGE as usize);
            }
            self.pooled.set(self.pooled.get() & !(1 << slot));
        }

        fn stage_quiet_slots(&mut self) {
            let live = self.world.live.as_mut().unwrap();
            let cfg = crate::skip::SkipConfig { check: true, skip: false, quiet_min: 1, max_age: 8 };
            *live.skip.get_mut() = crate::skip::SkipFilter::new(cfg);
            let base = self.slot(0) as u64;
            self.world.stage(base, 3 * PAGE);
            self.world.begin_present();
            self.world.begin_submission();
            self.world.stage(base, 3 * PAGE);
            self.world.begin_submission();
            self.world.stage(base, 2 * PAGE);
            assert!(self.world.live.as_ref().unwrap().seen.borrow().covered(0, 1));
        }
    }

    #[test]
    fn hybrid_world_reads_mixed_slots_and_stages_only_copy_backing() {
        let test = Hybrid::new();
        test.overlay(1, 0x42);
        let world = &test.world;
        let base = test.slot(0) as u64;
        let start = base + PAGE - 5;
        let len = PAGE as usize + 10;
        let expected = [vec![0x11; 5], vec![0x42; PAGE as usize], vec![0x33; 5]].concat();
        world.stage(start, len as u64);
        assert_eq!(world.stage_stats().read, 2);
        assert_eq!(world.stage_stats().copied, 2);
        assert_eq!(world.read(start, len).unwrap().as_ref(), expected);
        assert!(world.fully_shown(start, len as u64));
        assert_eq!(world.slot_stamp(base + PAGE), None);
        let mut parts = Vec::new();
        world.for_each_part(start, len as u64, |off, n, bytes| parts.push((off, n, bytes.unwrap()[0])));
        assert_eq!(parts, [(0, 5, 0x11), (5, PAGE, 0x42), (PAGE + 5, 5, 0x33)]);
        let probe = world.probe(start, len as u64);
        assert_eq!((probe.shown, probe.real, probe.staged), (3, 3, 2));

        let heap = crate::reachstat::Geometry { start: base + PAGE - 32, count: 2, slot_bytes: 32 };
        let mut shadow = [[0; 3]; 2];
        let mut stamps = [u64::MAX; 2];
        let mut changed = Vec::new();
        let compared = crate::descread::compare(world, &|at| world.slot_stamp(at), heap, true, &[(heap.start, 64)], &mut shadow, &mut stamps, &mut changed);
        assert_eq!(compared.slots_compared, 2);
        assert_eq!(changed, [(0, [0x1111_1111; 3]), (1, [0x4242_4242; 3])]);

        // The movie path sees a newer Wine write without changing the staged copy.
        test.values.set([Some(0x55), None, Some(0x33), None]);
        let mut movie = vec![0xff; (2 * PAGE) as usize + 10];
        assert_eq!(world.read_title(start, &mut movie), (2 * PAGE) as usize + 5);
        assert_eq!(&movie[..5], &[0x55; 5]);
        assert_eq!(&movie[5..5 + PAGE as usize], vec![0x42; PAGE as usize]);
        assert_eq!(&movie[movie.len() - 5..], &[0; 5]);
        assert_eq!(world.read(start, len).unwrap().as_ref(), expected);
        let (bytes, present, total) = world.read_lenient(base + 3 * PAGE - 4, 8);
        assert_eq!((bytes, present, total), (vec![0x33, 0x33, 0x33, 0x33, 0, 0, 0, 0], 1, 2));
        assert!(world.read(base + 3 * PAGE - 4, 8).is_none());
        assert!(!world.fully_shown(base + 3 * PAGE - 4, 8));
    }

    #[test]
    fn hybrid_world_refreshes_after_an_unobserved_remap_within_one_present() {
        let test = Hybrid::new();
        let world = &test.world;
        let base = test.slot(0) as u64;
        assert_eq!(&*world.read(base, 2).unwrap(), &[0x11; 2]);
        world.begin_submission();
        assert_eq!(&*world.read(base, 2).unwrap(), &[0x11; 2]);
        assert_eq!(world.stage_stats().served, 1);
        let present = world.present_gen();

        test.overlay(0, 0x42);
        test.restore(0, 0xbb);
        test.values.set([Some(0x77), None, None, None]);
        assert_eq!(&*world.read(base, 2).unwrap(), &[0x77; 2]);
        assert_eq!(world.present_gen(), present);
        assert_eq!(world.stage_stats().read, 2);

        test.overlay(0, 0x42);
        assert_eq!(&*world.read(base, 2).unwrap(), &[0x42; 2]);
        // SAFETY: this test still owns the mapped overlay.
        unsafe { test.slot(0).write(0x63) };
        assert_eq!(&*world.read(base, 2).unwrap(), &[0x63, 0x42]);
        assert_eq!(world.stage_stats().read, 2);
    }

    #[test]
    fn hybrid_remap_invalidates_only_the_changed_slot() {
        let mut test = Hybrid::new();
        test.stage_quiet_slots();
        let world = &test.world;
        let base = test.slot(0) as u64;
        let before = world.stage_stats();

        // The source bytes match the old copy, but the mapping changed twice.
        test.overlay(1, 0x42);
        test.restore(1, 0x22);
        world.stage(base, 3 * PAGE);
        let after = world.stage_stats();
        assert_eq!(after.read - before.read, 1);
        assert_eq!(after.copied - before.copied, 1, "the remapped slot lost its hash");
        assert_eq!(after.served - before.served, 1, "slot 2 retained its present entry");
        assert_eq!(world.skip_stats().1.would_skip, 0, "the remapped slot lost its skip prediction");
        let live = world.live.as_ref().unwrap();
        let epoch = live.seen.borrow().epoch();
        for slot in [0, 2] {
            assert!(live.skip.borrow().would_skip(slot, epoch, world.slot_id(slot)));
        }
    }

    #[test]
    fn hybrid_mapping_history_overflow_invalidates_all_slots() {
        let mut test = Hybrid::new();
        test.stage_quiet_slots();
        let world = &test.world;
        let base = test.slot(0) as u64;
        let before = world.stage_stats();

        // More changes than the history holds, all at the same slot.
        let at = test.slot(1);
        for _ in 0..4096 {
            // SAFETY: this test owns the slot, and stages it only after restoring it.
            unsafe {
                world.pool.map_pages(test.overlay.class, &[test.overlay.first], at).unwrap();
                world.pool.unmap(at, 1, Restore::ReadWrite).unwrap();
            }
        }
        world.stage(base, 3 * PAGE);
        let after = world.stage_stats();
        assert_eq!(after.read - before.read, 3);
        assert_eq!(after.copied - before.copied, 3);
        assert_eq!(world.skip_stats().1.would_skip, 0);
    }

    #[test]
    fn hybrid_gpu_view_queues_both_backings_and_clears_a_copy_hole() {
        let test = Hybrid::new();
        test.overlay(1, 0x42);
        let world = &test.world;
        let base = test.slot(0) as u64;
        assert_eq!(world.gpu_view(base, 2 * PAGE).unwrap().1, 0);
        assert_eq!(world.pool.pending_binds(), 2);
        assert_eq!(world.pool.page_at(base), None);
        // SAFETY: this test owns the separate Wine and overlay mappings.
        assert_eq!(unsafe { (test.slot(0).read(), test.slot(1).read()) }, (0xaa, 0x42));

        test.values.set([None, None, None, None]);
        world.begin_present();
        world.begin_submission();
        world.ensure_range(base, 2 * PAGE);
        assert_eq!(world.pool.pending_binds(), 3, "the old copy receives a null bind");
        assert_eq!(world.pool.page_at(base), None);
        assert_eq!(unsafe { test.slot(0).read() }, 0xaa);
        assert!(!world.fully_shown(base, 2 * PAGE));
    }

    /// A title memory of a few 4 KiB pieces; everything else is unreadable.
    struct Fake {
        base: u64,
        pieces: HashMap<u64, Vec<u8>>,
    }

    impl TitleSource for Fake {
        fn read(&self, addr: u64, out: &mut [u8]) -> usize {
            let mut done = 0;
            while done < out.len() {
                let at = addr + done as u64;
                let piece = (at - self.base) / 4096;
                let Some(p) = self.pieces.get(&piece) else { break };
                let off = ((at - self.base) % 4096) as usize;
                let n = (4096 - off).min(out.len() - done);
                out[done..done + n].copy_from_slice(&p[off..off + n]);
                done += n;
            }
            done
        }
    }

    #[test]
    fn parallel_staging_matches_serial_mirror_hashes_and_counters() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::thread::{self, ThreadId};

        struct ObservedSource {
            memory: Fake,
            renderer: ThreadId,
            worker_read: Arc<AtomicBool>,
        }

        impl TitleSource for ObservedSource {
            fn read(&self, addr: u64, out: &mut [u8]) -> usize {
                if thread::current().id() != self.renderer {
                    self.worker_read.store(true, Ordering::Relaxed);
                }
                self.memory.read(addr, out)
            }

            fn as_sync(&self) -> Option<&(dyn TitleSource + Sync)> {
                Some(self)
            }
        }

        let base = 0x10_0000;
        let slots = 4 * STAGE_RUN + 3;
        let span = slots as u64 * PAGE;
        let run = |threads| {
            let worker_read = Arc::new(AtomicBool::new(false));
            let source = |step: u8| {
                let mut pieces = HashMap::new();
                for (slot, byte) in [(0, 0x11), (STAGE_RUN - 1, 0x22), (STAGE_RUN, 0), (2 * STAGE_RUN, 0x33 + step), (3 * STAGE_RUN, 0x44), (slots - 1, 0x55)] {
                    for piece in 0..16 {
                        if !(slot == 3 * STAGE_RUN && piece == 2 || slot == STAGE_RUN - 1 && step == 1) {
                            pieces.insert((slot * 16 + piece) as u64, vec![byte; 4096]);
                        }
                    }
                }
                Box::new(ObservedSource { memory: Fake { base, pieces }, renderer: thread::current().id(), worker_read: worker_read.clone() })
            };
            let space = AddrSpace::reserve(base, span, true).unwrap();
            let pool = Arc::new(Pool::new_cpu_test(space.host_base, span, 8));
            let plan = PoolPlan { s_bytes: 8 * PAGE, v_bytes: 0 };
            let mut live = LiveMem::new(source(0));
            live.plan = crate::readhash::Plan { chunk: 0, threads, resume: true };
            live.per = crate::staged::StagePer::submission();
            live.skip = RefCell::new(crate::skip::SkipFilter::new(Default::default()));
            let mut world = World::assemble(pool, space, Backing::reserve(plan).unwrap(), plan, Some(live), 0);
            let mut snapshots = Vec::new();
            for step in 0..2 {
                world.live.as_mut().unwrap().src = source(step);
                world.stage(base, span);
                let mut mirror = Vec::new();
                world.for_each_part(base, span, |_, _, bytes| mirror.push(bytes.map(<[u8]>::to_vec)));
                let seen = {
                    let table = world.live.as_ref().unwrap().seen.borrow();
                    (0..slots).map(|s| table.get(s)).collect::<Vec<_>>()
                };
                // The wall-clock counter measures the execution time of each path.
                let stats = StageStats { ns: 0, ..world.stage_stats() };
                snapshots.push((mirror, seen, stats));
                world.begin_submission();
            }
            assert_eq!(worker_read.load(Ordering::Relaxed), threads > 1);
            let l = world.live.as_ref().unwrap();
            let batch_size = if threads == 1 { 0 } else { STAGE_RUN * threads };
            assert_eq!(l.batch_reads.borrow().len(), batch_size);
            snapshots
        };

        let serial = run(1);
        let parallel = run(4);
        for ((serial_bytes, serial_seen, serial_stats), (parallel_bytes, parallel_seen, parallel_stats)) in serial.iter().zip(&parallel) {
            assert!(serial_bytes == parallel_bytes, "mirror bytes differ");
            assert_eq!(serial_seen, parallel_seen);
            assert_eq!(serial_stats, parallel_stats);
        }
        let (bytes, seen, stats) = &parallel[1];
        assert!(bytes[STAGE_RUN - 1].is_none());
        assert_eq!(seen[STAGE_RUN - 1].hash, 0);
        assert_eq!(bytes[2 * STAGE_RUN].as_deref().unwrap()[0], 0x34);
        assert_eq!(bytes[3 * STAGE_RUN].as_deref().unwrap()[2 * 4096], 0);
        assert_eq!((stats.copied, stats.unchanged, stats.zero_skipped, stats.partial, stats.reread_changed), (6, 4, 1, 2, 1));
    }

    #[test]
    fn read_pieces_zeroes_what_it_cannot_read_and_counts_the_rest() {
        let base = 0x10_0000u64;
        let mut pieces = HashMap::new();
        // Pieces 0, 1 and 3 readable; piece 2 and everything from 4 on are not.
        for p in [0u64, 1, 3] {
            pieces.insert(p, vec![0x44u8; 4096]);
        }
        let src = Fake { base, pieces };
        let mut out = vec![0xffu8; 6 * 4096];
        assert_eq!(read_pieces(&src, base, &mut out), 3 * 4096);
        assert!(out[..8192].iter().all(|&b| b == 0x44) && out[8192..12288].iter().all(|&b| b == 0));
        assert!(out[12288..16384].iter().all(|&b| b == 0x44), "a piece after a fault is read again on its own");
        assert!(out[16384..].iter().all(|&b| b == 0));
        // A range that starts and ends inside pieces.
        let mut out = vec![0xffu8; 100];
        assert_eq!(read_pieces(&src, base + 4096 - 50, &mut out), 100);
        assert!(out.iter().all(|&b| b == 0x44));
        let mut out = vec![0xffu8; 100];
        assert_eq!(read_pieces(&src, base + 3 * 4096 + 4096 - 50, &mut out), 50);
        assert!(out[..50].iter().all(|&b| b == 0x44) && out[50..].iter().all(|&b| b == 0));
        // Nothing readable at all.
        let mut out = vec![0xffu8; 9000];
        assert_eq!(read_pieces(&src, base + 0x4000, &mut out), 0);
        assert!(out.iter().all(|&b| b == 0));
    }

    #[test]
    fn read_slots_reports_whole_partial_and_unreadable_slots() {
        let base = 0x10_0000u64;
        let mut pieces = HashMap::new();
        // Slot 0 whole (16 pieces of 0x11); slot 1 has only its first and third piece; slot 2 nothing; slot 3 whole.
        for p in 0..16u64 {
            pieces.insert(p, vec![0x11u8; 4096]);
            pieces.insert(48 + p, vec![0x33u8; 4096]);
        }
        pieces.insert(16, vec![0x22u8; 4096]);
        pieces.insert(18, vec![0x22u8; 4096]);
        let src = Fake { base, pieces };
        let mut buf = vec![0xffu8; 4 * PAGE as usize];
        let hows = read_slots(&src, base, &mut buf);
        assert_eq!(hows, [Readable::Whole, Readable::Partly, Readable::No, Readable::Whole]);
        assert!(buf[..PAGE as usize].iter().all(|&b| b == 0x11));
        let s1 = &buf[PAGE as usize..2 * PAGE as usize];
        assert!(s1[..4096].iter().all(|&b| b == 0x22) && s1[4096..8192].iter().all(|&b| b == 0));
        assert!(s1[8192..12288].iter().all(|&b| b == 0x22) && s1[12288..].iter().all(|&b| b == 0));
        assert!(buf[3 * PAGE as usize..].iter().all(|&b| b == 0x33), "a slot after a fault is read again on its own");
    }

    #[test]
    fn class_decision_follows_the_declared_ranges() {
        let mut bits = vec![0u64; 4];
        // Nothing declared: class V.
        assert_eq!(decide_class(1 << 30, Some(&[5]), &[], &bits), PageClass::V);
        // A range declared before the page is staged (slots 4..=6, as `add_cpu_read_range` sets them): class S.
        assert!(declare_slot(&mut bits, 4) && declare_slot(&mut bits, 5) && declare_slot(&mut bits, 6));
        assert!(!declare_slot(&mut bits, 5), "a slot declared twice is not new");
        assert_eq!(decide_class(1 << 30, Some(&[5]), &[], &bits), PageClass::S);
        // A page shown in a declared slot and an undeclared one is S; a page shown only elsewhere is V; an unshown page is V.
        assert_eq!(decide_class(1 << 30, Some(&[40, 6]), &[], &bits), PageClass::S);
        assert_eq!(decide_class(1 << 30, Some(&[40]), &[], &bits), PageClass::V);
        assert_eq!(decide_class(1 << 30, None, &[], &bits), PageClass::V);
        // A slot past the bitmap is undeclared.
        assert_eq!(decide_class(1 << 30, Some(&[9999]), &[], &bits), PageClass::V);
        // Switch off (no class V bytes): S for every page, declared or not.
        assert_eq!(decide_class(0, Some(&[5]), &[], &bits), PageClass::S);
        assert_eq!(decide_class(0, Some(&[40]), &[], &bits), PageClass::S);
        // The replay's sorted ranges still decide as before.
        assert_eq!(decide_class(1 << 30, Some(&[12]), &[(10, 3)], &bits), PageClass::S);
        assert_eq!(decide_class(1 << 30, Some(&[13]), &[(10, 3)], &bits), PageClass::V);
    }

    #[test]
    fn the_hash_sees_every_change_and_every_zero_page() {
        let mut page = vec![0u8; PAGE as usize];
        let (h0, z0) = page_hash(&page);
        assert!(z0 && h0 != 0);
        for at in [0usize, 31, 32, 4095, 4096, 65535] {
            page[at] = 1;
            let (h, z) = page_hash(&page);
            assert!(!z && h != h0, "a byte at {at}");
            page[at] = 0;
        }
        let (h1, _) = page_hash(&vec![1u8; PAGE as usize]);
        assert_ne!(h1, h0);
    }

    #[test]
    fn the_stage_decision_copies_only_what_changed() {
        use StageAction::*;
        assert_eq!(stage_decision(7, 7, false, true, true), Unchanged);
        assert_eq!(stage_decision(7, 7, false, false, false), Copy, "a slot that is not shown is shown again and copied");
        assert_eq!(stage_decision(7, 8, false, true, true), Copy);
        assert_eq!(stage_decision(0, 8, true, false, false), ZeroSkip);
        assert_eq!(stage_decision(5, 8, true, true, true), Copy, "a zero page over a page with memory is written");
        assert_eq!(stage_decision(8, 8, true, true, false), Unchanged);
    }

    #[test]
    fn self_memory_reads_our_own_bytes_and_stops_at_unmapped_memory() {
        let data: Vec<u8> = (0..8192u32).map(|i| (i * 7) as u8).collect();
        let mut out = vec![0u8; 8192];
        assert_eq!(SelfMemory.read(data.as_ptr() as u64, &mut out), 8192);
        assert_eq!(out, data);
        // A freshly reserved no-access range cannot be read.
        let hole = tessera_pool::reserve(65536).expect("reserve");
        assert_eq!(SelfMemory.read(hole as u64, &mut out), 0);
        // SAFETY: the range came from `reserve`.
        unsafe { tessera_pool::release(hole, 65536).unwrap() };
    }

    #[test]
    fn exact_reservation_and_the_fallback_offset() {
        let base = 0x2_0000_0000u64;
        let a = AddrSpace::reserve(base, 4 * PAGE, false).expect("reserve");
        assert!(a.exact, "the range at {base:#x} should be free in a test process");
        assert_eq!(a.host(base + 5), base + 5);
        // The same range again is taken: the second reservation moves.
        let b = AddrSpace::reserve(base, 4 * PAGE, false).expect("fallback");
        assert!(!b.exact);
        assert_ne!(b.host_base, base);
        assert_eq!(b.host(base + 0x1_0004), b.host_base + 0x1_0004);
        assert!(b.contains(base, 4 * PAGE) && !b.contains(base, 4 * PAGE + 1) && !b.contains(base - 1, 2));
        // A forced offset never takes the exact range.
        drop(a);
        let c = AddrSpace::reserve(base, 4 * PAGE, true).expect("forced");
        assert!(!c.exact);
    }
}
