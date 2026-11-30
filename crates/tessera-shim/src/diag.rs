//! Boot diagnostics, always on: a ring of the last calls made across the interfaces, counters, the
//! Present counter line, and a guard that reports the ring when no Present arrives for 30 s.
//!
//! The ring holds the sync, pacing, creation and queue calls and every call of an unfilled slot. It
//! does not hold command-list recording calls (hundreds of thousands a frame would push everything
//! else out) or `GetCompletedValue` (a poll); the last poll is kept apart.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::log::shim_log;
use crate::object::interfaces;

pub(crate) const RING: usize = 32;
/// How long without a Present counts as a stall.
pub(crate) const STALL_MS: u64 = 30_000;
const PRESENT_LINE_EVERY: u64 = 60;

/// One noted call. `slot` is the index in the newer layout's table (byte offset / 8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub interface: usize,
    pub slot: usize,
    pub thread: u32,
    pub ms: u32,
}

impl Entry {
    fn pack(self) -> u64 {
        (self.interface as u64 + 1)
            | (self.slot as u64 & 0xffff) << 8
            | (u64::from(self.thread) & 0xffff) << 24
            | (u64::from(self.ms) & 0xff_ffff) << 40
    }

    fn unpack(word: u64) -> Option<Self> {
        let interface = (word & 0xff).checked_sub(1)? as usize;
        Some(Self {
            interface,
            slot: (word >> 8 & 0xffff) as usize,
            thread: (word >> 24 & 0xffff) as u32,
            ms: (word >> 40) as u32,
        })
    }

    /// `ID3D12CommandQueue::Signal (0x80)`.
    pub(crate) fn describe(self) -> String {
        let (name, slots) = interfaces().get(self.interface).copied().unwrap_or(("?", &[]));
        let method = slots.get(self.slot).map_or("unknown slot", |s| s.name);
        format!("{name}::{method} (0x{:x})", self.slot * 8)
    }
}

/// A lock-free ring of the last [`RING`] entries. Readers racing writers may see a mix of two
/// laps, which is fine for a diagnostic.
pub(crate) struct CallRing {
    words: [AtomicU64; RING],
    next: AtomicU64,
}

impl CallRing {
    pub(crate) const fn new() -> Self {
        Self {
            words: [const { AtomicU64::new(0) }; RING],
            next: AtomicU64::new(0),
        }
    }

    pub(crate) fn note(&self, entry: Entry) {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        self.words[n as usize % RING].store(entry.pack(), Ordering::Relaxed);
    }

    /// The entries still held, oldest first.
    pub(crate) fn recent(&self) -> Vec<Entry> {
        let end = self.next.load(Ordering::Relaxed);
        (end.saturating_sub(RING as u64)..end)
            .filter_map(|n| Entry::unpack(self.words[n as usize % RING].load(Ordering::Relaxed)))
            .collect()
    }
}

static CALLS: CallRing = CallRing::new();
/// Calls of unfilled slots, by interface and slot of the newer layout (the census numbering).
static UNFILLED: [[AtomicU64; crate::object::TABLE_SLOTS]; 16] =
    [const { [const { AtomicU64::new(0) }; crate::object::TABLE_SLOTS] }; 16];
/// How many slots the unfilled-call report lists.
pub(crate) const UNFILLED_TOP: usize = 20;
/// The report is repeated every this many Presents.
const UNFILLED_LINE_EVERY: u64 = 600;
static START: OnceLock<Instant> = OnceLock::new();
pub(crate) static PRESENTS: AtomicU64 = AtomicU64::new(0);
pub(crate) static EXECUTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static SIGNALS: AtomicU64 = AtomicU64::new(0);
pub(crate) static UNFILLED_CALLS: AtomicU64 = AtomicU64::new(0);
pub(crate) static WRITE_FAILURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static GUARDED_STORES: AtomicU64 = AtomicU64::new(0);
pub(crate) static WPM_STORES: AtomicU64 = AtomicU64::new(0);
/// Bottom-of-pipe stores whose address fell inside a fence's value; how many of those woke an armed event or found a thread
/// blocked in `SetEventOnCompletion`; how many armed events they set; how many blocked threads they notified.
pub(crate) static FENCE_STORES: AtomicU64 = AtomicU64::new(0);
pub(crate) static FENCE_STORES_WAKING: AtomicU64 = AtomicU64::new(0);
pub(crate) static FENCE_STORE_EVENTS_SET: AtomicU64 = AtomicU64::new(0);
pub(crate) static FENCE_STORE_BLOCKED_NOTIFIED: AtomicU64 = AtomicU64::new(0);
/// Guarded stores that found their destination in the query cache, queries made instead, entries dropped (by a
/// notice or a contained fault), and notices received.
pub(crate) static BOP_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
pub(crate) static BOP_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static BOP_CACHE_INVALIDATIONS: AtomicU64 = AtomicU64::new(0);
pub(crate) static BOP_CACHE_NOTICES: AtomicU64 = AtomicU64::new(0);
/// The uniform region each cache-filling `VirtualQuery` reported: how many, and the smallest and largest in bytes.
pub(crate) static BOP_REGION_COUNT: AtomicU64 = AtomicU64::new(0);
pub(crate) static BOP_REGION_MIN: AtomicU64 = AtomicU64::new(u64::MAX);
pub(crate) static BOP_REGION_MAX: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
pub(crate) fn note_region(bytes: u64) {
    BOP_REGION_COUNT.fetch_add(1, Ordering::Relaxed);
    BOP_REGION_MIN.fetch_min(bytes, Ordering::Relaxed);
    BOP_REGION_MAX.fetch_max(bytes, Ordering::Relaxed);
}

fn region_mib(bytes: u64) -> f64 {
    if bytes == u64::MAX { 0.0 } else { bytes as f64 / (1u64 << 20) as f64 }
}
/// Milliseconds since the first device of the process; `u64::MAX` before the first Present.
static LAST_PRESENT_MS: AtomicU64 = AtomicU64::new(u64::MAX);
static LAST_LINE_MS: AtomicU64 = AtomicU64::new(0);
static LAST_POLL: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static LAST_SIGNAL: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

pub(crate) fn now_ms() -> u64 {
    START.get().map_or(0, |s| s.elapsed().as_millis() as u64)
}

fn thread_index() -> u32 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static INDEX: u32 = NEXT.fetch_add(1, Ordering::Relaxed) as u32;
    }
    INDEX.with(|i| *i)
}

/// Notes a call of `interface` (an `object::DEVICE`-style index) at `slot` of the newer layout.
pub(crate) fn note(interface: usize, slot: usize) {
    CALLS.note(Entry {
        interface,
        slot,
        thread: thread_index(),
        ms: now_ms() as u32,
    });
}

/// Counts one call of an unfilled slot. `slot` is the index in the newer layout's table.
pub(crate) fn count_unfilled(interface: usize, slot: usize) {
    if let Some(count) = UNFILLED.get(interface).and_then(|row| row.get(slot)) {
        count.fetch_add(1, Ordering::Relaxed);
    }
}

/// The `n` most called unfilled slots, most called first: `(interface, slot, calls)`.
pub(crate) fn unfilled_top(n: usize) -> Vec<(usize, usize, u64)> {
    let mut all: Vec<(usize, usize, u64)> = UNFILLED
        .iter()
        .enumerate()
        .flat_map(|(i, row)| {
            row.iter()
                .enumerate()
                .map(move |(slot, c)| (i, slot, c.load(Ordering::Relaxed)))
        })
        .filter(|&(_, _, calls)| calls > 0)
        .collect();
    all.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    all.truncate(n);
    all
}

/// The lines of the unfilled-call report: the total and the top [`UNFILLED_TOP`] slots with
/// interface, method, offset and calls. A slot the title calls often and we answer with
/// `E_NOTIMPL` or 0 is a suspect for anything that goes wrong later.
pub(crate) fn unfilled_report(reason: &str) -> Vec<String> {
    let top = unfilled_top(UNFILLED_TOP);
    let mut lines = vec![format!(
        "tessera-shim: unfilled calls ({reason}): total {}, {} slots called, top {}:",
        UNFILLED_CALLS.load(Ordering::Relaxed),
        unfilled_top(usize::MAX).len(),
        top.len()
    )];
    for (interface, slot, calls) in top {
        let entry = Entry { interface, slot, thread: 0, ms: 0 };
        lines.push(format!("tessera-shim:   {calls} x {}", entry.describe()));
    }
    lines
}

fn log_unfilled(reason: &str) {
    for line in unfilled_report(reason) {
        crate::log::emit(&line);
    }
}

/// Failures of one method are written this many times; later ones are only counted.
pub(crate) const REJECTIONS_LOGGED: u32 = 20;
pub(crate) static REJECTED: AtomicU64 = AtomicU64::new(0);

/// Called by [`invalid!`] when a method hands `E_INVALIDARG` back. Writes one line for each of
/// the first [`REJECTIONS_LOGGED`] failures of a method: the method's Rust path, the source line
/// and the details the call site names (sizes, flags, dimensions, formats).
pub(crate) fn rejected(site: &str, line: u32, detail: std::fmt::Arguments<'_>) -> crate::object::HRESULT {
    log_failure(crate::object::E_INVALIDARG, site, line, detail)
}

/// As [`rejected`], for any failing HRESULT.
pub(crate) fn log_failure(
    hr: crate::object::HRESULT,
    site: &str,
    line: u32,
    detail: std::fmt::Arguments<'_>,
) -> crate::object::HRESULT {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static SEEN: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);
    REJECTED.fetch_add(1, Ordering::Relaxed);
    let method = site.strip_suffix("::here").unwrap_or(site);
    let method = method.strip_prefix("tessera_shim::").unwrap_or(method);
    let n = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let n = seen.get_or_insert_with(Default::default).entry(format!("{method}:{line}")).or_default();
        *n += 1;
        *n
    };
    if n <= REJECTIONS_LOGGED {
        shim_log!(
            "tessera-shim: {method} (line {line}) returned {:#010x} (time {n} at this site) +{:.3}s thread {}: {detail}",
            hr as u32,
            now_ms() as f64 / 1e3,
            thread_index()
        );
    }
    hr
}

/// `E_INVALIDARG`, logged. `invalid!()` names the method and line; `invalid!("size {}", n)`
/// adds the arguments that decided it.
macro_rules! invalid {
    () => { $crate::diag::invalid!("") };
    ($($arg:tt)+) => {{
        fn here() {}
        $crate::diag::rejected(std::any::type_name_of_val(&here), line!(), format_args!($($arg)+))
    }};
}
pub(crate) use invalid;

/// Any failing HRESULT, logged as [`invalid!`] is: `failed!(E_OUTOFMEMORY, "size {}", n)`.
macro_rules! failed {
    ($hr:expr, $($arg:tt)+) => {{
        fn here() {}
        $crate::diag::log_failure($hr, std::any::type_name_of_val(&here), line!(), format_args!($($arg)+))
    }};
}
pub(crate) use failed;

/// How many recent memory calls the breakpoint report prints.
const MEMORY_RING: usize = 64;
static MEMORY_CALLS: crate::ledger::Tracked<std::collections::VecDeque<String>> =
    crate::ledger::Tracked::new(crate::ledger::LockId::MemoryRing, std::collections::VecDeque::new());

/// Notes one resource, heap or allocation-info call (description, result, address) in a ring of the
/// last 64, printed by the breakpoint report.
pub(crate) fn memory_note(line: String) {
    let mut ring = MEMORY_CALLS.lock();
    if ring.len() == MEMORY_RING {
        ring.pop_front();
    }
    ring.push_back(format!("+{:.3}s {line}", now_ms() as f64 / 1000.0));
}

/// The memory ring, oldest first, as report lines.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn memory_report() -> Vec<String> {
    let ring = MEMORY_CALLS.lock();
    let mut lines = vec![format!(
        "tessera-shim: last {} memory calls (heaps, resources, allocation info), oldest first; {} addresses or offsets were not 64 KiB multiples in all:",
        ring.len(),
        UNALIGNED_TOTAL.load(Ordering::Relaxed)
    )];
    lines.extend(ring.iter().map(|l| format!("tessera-shim:   {l}")));
    lines
}

static UNALIGNED_TOTAL: AtomicU64 = AtomicU64::new(0);
/// At most this many lines name an address or offset that is not a multiple of 64 KiB.
const UNALIGNED_LINES: u64 = 200;

/// Logs (the first 200 times) a placed or reserved resource's offset or address, a heap address or
/// a page-mapping address that is not a multiple of 64 KiB; always counts it.
pub(crate) fn note_unaligned(what: &str, value: u64) {
    if value.is_multiple_of(65536) {
        return;
    }
    let n = UNALIGNED_TOTAL.fetch_add(1, Ordering::Relaxed);
    if n < UNALIGNED_LINES {
        shim_log!("tessera-shim: not a 64 KiB multiple: {what} {value:#x} (no. {})", n + 1);
    }
}

/// The title read a fence's completed value.
pub(crate) fn polled(fence: u64, value: u64) {
    LAST_POLL[0].store(fence, Ordering::Relaxed);
    LAST_POLL[1].store(value, Ordering::Relaxed);
}

/// A queue Signal (or a CPU Signal) set a fence.
pub(crate) fn signalled(fence: u64, value: u64) {
    LAST_SIGNAL[0].store(fence, Ordering::Relaxed);
    LAST_SIGNAL[1].store(value, Ordering::Relaxed);
}

/// Called once for the first device: starts the clock and the guard thread.
pub(crate) fn device_created(line: &str) {
    START.get_or_init(Instant::now);
    shim_log!("tessera-shim: device created: {line}");
    exit_reports::install();
    static GUARD: std::sync::Once = std::sync::Once::new();
    GUARD.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("tessera-shim guard".into())
            .spawn(|| {
                let mut guard = Guard::default();
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    guard_tick(&mut guard);
                }
            });
    });
}

/// One Present. Writes the first-present line and a line every 60.
pub(crate) fn presented(extra: &dyn Fn() -> String) {
    let n = PRESENTS.fetch_add(1, Ordering::Relaxed) + 1;
    let now = now_ms();
    LAST_PRESENT_MS.store(now, Ordering::Relaxed);
    if n == 1 {
        shim_log!("tessera-shim: first Present after {:.3} s", now as f64 / 1e3);
    }
    if n.is_multiple_of(UNFILLED_LINE_EVERY) {
        log_unfilled(&format!("present {n}"));
    }
    if n.is_multiple_of(PRESENT_LINE_EVERY) {
        if crate::watch_probe::enabled() {
            for line in crate::watch_probe::period_lines(n / PRESENT_LINE_EVERY) {
                crate::log::emit(&line);
            }
        }
        let before = LAST_LINE_MS.swap(now, Ordering::Relaxed);
        shim_log!(
            "tessera-shim: presents={n} elapsed={:.2}s rate={:.1}/s executes={} signals={} unfilled_calls={} write_failures={} guarded_stores={} wpm_stores={} bop_cache_hits={} bop_cache_misses={} bop_cache_invalidations={} bop_cache_notices={} bop_region_count={} bop_region_min_mib={:.3} bop_region_max_mib={:.3} fence_stores={} fence_stores_waking={} fence_store_events_set={} fence_store_blocked_notified={}{}; {}",
            now as f64 / 1e3,
            PRESENT_LINE_EVERY as f64 * 1e3 / now.saturating_sub(before).max(1) as f64,
            EXECUTES.load(Ordering::Relaxed),
            SIGNALS.load(Ordering::Relaxed),
            UNFILLED_CALLS.load(Ordering::Relaxed),
            WRITE_FAILURES.load(Ordering::Relaxed),
            GUARDED_STORES.load(Ordering::Relaxed),
            WPM_STORES.load(Ordering::Relaxed),
            BOP_CACHE_HITS.load(Ordering::Relaxed),
            BOP_CACHE_MISSES.load(Ordering::Relaxed),
            BOP_CACHE_INVALIDATIONS.load(Ordering::Relaxed),
            BOP_CACHE_NOTICES.load(Ordering::Relaxed),
            BOP_REGION_COUNT.load(Ordering::Relaxed),
            region_mib(BOP_REGION_MIN.load(Ordering::Relaxed)),
            region_mib(BOP_REGION_MAX.load(Ordering::Relaxed)),
            FENCE_STORES.load(Ordering::Relaxed),
            FENCE_STORES_WAKING.load(Ordering::Relaxed),
            FENCE_STORE_EVENTS_SET.load(Ordering::Relaxed),
            FENCE_STORE_BLOCKED_NOTIFIED.load(Ordering::Relaxed),
            crate::hooks::pool_status(),
            extra(),
        );
    }
}

/// The process's memory now: `rss=<MiB> private=<MiB>` (working set and committed private bytes), the shim's own record
/// buffers are in [`crate::backend::Context::memory_line`].
pub(crate) fn memory_figures() -> String {
    let (rss, private) = process_memory();
    format!("rss={} MiB private={} MiB", rss >> 20, private >> 20)
}

/// `(resident set, private/committed)` bytes of this process; zeros when the system will not say.
#[cfg(windows)]
fn process_memory() -> (u64, u64) {
    #[repr(C)]
    struct Counters {
        cb: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_non_paged: usize,
        quota_non_paged: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(process: *mut std::ffi::c_void, counters: *mut Counters, cb: u32) -> i32;
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
    }
    // SAFETY: a plain call with a block of the stated size.
    unsafe {
        let mut c: Counters = std::mem::zeroed();
        c.cb = size_of::<Counters>() as u32;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) == 0 {
            return (0, 0);
        }
        (c.working_set as u64, c.pagefile as u64)
    }
}

#[cfg(not(windows))]
fn process_memory() -> (u64, u64) {
    let Ok(text) = std::fs::read_to_string("/proc/self/statm") else { return (0, 0) };
    let f: Vec<u64> = text.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    match f.as_slice() {
        [_, resident, _, _, _, data, ..] => (resident * 4096, data * 4096),
        _ => (0, 0),
    }
}

/// Whether `limit_ms` have passed since the last Present (or since creation, before the first).
pub(crate) fn stalled(now_ms: u64, created_ms: u64, last_present_ms: Option<u64>, limit_ms: u64) -> bool {
    now_ms.saturating_sub(last_present_ms.unwrap_or(created_ms)) >= limit_ms
}

/// Fires once per gap: it re-arms when a Present arrives.
#[derive(Default)]
pub(crate) struct Guard {
    fired: bool,
}

impl Guard {
    pub(crate) fn tick(&mut self, stalled: bool) -> bool {
        let fire = stalled && !self.fired;
        self.fired = stalled;
        fire
    }
}

fn guard_tick(guard: &mut Guard) {
    let last = LAST_PRESENT_MS.load(Ordering::Relaxed);
    let now = now_ms();
    let stalled = stalled(now, 0, (last != u64::MAX).then_some(last), STALL_MS);
    if guard.tick(stalled) {
        for line in stall_report(&CALLS, now) {
            crate::log::emit(&line);
        }
    }
}

/// The lines the guard writes.
pub(crate) fn stall_report(ring: &CallRing, now_ms: u64) -> Vec<String> {
    let mut lines = vec![format!(
        "tessera-shim: STALL: no Present for {} s (device created {:.1} s ago, presents so far {}, executes {}, signals {})",
        STALL_MS / 1000,
        now_ms as f64 / 1e3,
        PRESENTS.load(Ordering::Relaxed),
        EXECUTES.load(Ordering::Relaxed),
        SIGNALS.load(Ordering::Relaxed),
    )];
    lines.push(format!(
        "tessera-shim: last fence signalled: fence 0x{:x} value {}; last completed value read: fence 0x{:x} value {}",
        LAST_SIGNAL[0].load(Ordering::Relaxed),
        LAST_SIGNAL[1].load(Ordering::Relaxed),
        LAST_POLL[0].load(Ordering::Relaxed),
        LAST_POLL[1].load(Ordering::Relaxed),
    ));
    lines.extend(unfilled_report("stall"));
    let recent = ring.recent();
    lines.push(format!("tessera-shim: last {} calls, oldest first:", recent.len()));
    for e in recent {
        lines.push(format!(
            "tessera-shim:   +{:.3}s thread {} {}",
            f64::from(e.ms) / 1e3,
            e.thread,
            e.describe()
        ));
    }
    lines
}

/// What is written when the process ends or the title stops on a breakpoint (its own asserts are
/// `int3`): the unfilled-call counts and the ring of last calls. Both are best effort. The
/// exception handler sees only a first-chance exception and writes nothing else.
mod exit_reports {
    use super::*;

    extern "C" fn at_exit() {
        log_unfilled("process exit");
    }

    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> i32;
    }

    #[cfg(windows)]
    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
    }

    #[cfg(windows)]
    #[repr(C)]
    struct ExceptionPointers {
        record: *const ExceptionRecord,
        context: *const std::ffi::c_void,
    }

    #[cfg(windows)]
    unsafe extern "system" {
        fn AddVectoredExceptionHandler(
            first: u32,
            handler: unsafe extern "system" fn(*const ExceptionPointers) -> i32,
        ) -> *mut std::ffi::c_void;
    }

    /// Writes the report for the first two breakpoints, then lets the search go on (0).
    #[cfg(windows)]
    unsafe extern "system" fn on_exception(info: *const ExceptionPointers) -> i32 {
        const BREAKPOINT: u32 = 0x8000_0003;
        static SEEN: AtomicU64 = AtomicU64::new(0);
        // SAFETY: the system passes valid exception pointers to a vectored handler.
        let code = unsafe { info.as_ref().and_then(|i| i.record.as_ref()).map(|r| r.code) };
        if code == Some(BREAKPOINT) && SEEN.fetch_add(1, Ordering::Relaxed) < 2 {
            for line in stall_report(&CALLS, now_ms()) {
                crate::log::emit(&line.replacen("STALL: no Present for 30 s", "BREAKPOINT in the title", 1));
            }
            for line in memory_report() {
                crate::log::emit(&line);
            }
        }
        0
    }

    pub(super) fn install() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            // SAFETY: `atexit` is the C runtime's; the callback is a plain function.
            unsafe { atexit(at_exit) };
            #[cfg(windows)]
            // SAFETY: a plain registration, first in the chain.
            unsafe {
                AddVectoredExceptionHandler(1, on_exception);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{DEVICE, QUEUE};

    #[test]
    fn the_ring_keeps_the_last_32_oldest_first() {
        let ring = CallRing::new();
        for i in 0..40 {
            ring.note(Entry { interface: QUEUE, slot: i, thread: 3, ms: i as u32 });
        }
        let recent = ring.recent();
        assert_eq!(recent.len(), RING);
        assert_eq!(recent[0].slot, 8);
        assert_eq!(recent[31].slot, 39);
        assert_eq!(recent[31].thread, 3);
        let few = CallRing::new();
        few.note(Entry { interface: DEVICE, slot: 78, thread: 1, ms: 5 });
        assert_eq!(few.recent().len(), 1);
    }

    #[test]
    fn entries_name_their_method() {
        let e = Entry { interface: DEVICE, slot: 0x280 / 8, thread: 1, ms: 0 };
        assert_eq!(e.describe(), "ID3D12Device11::WaitFrameEventX (0x280)");
        assert_eq!(Entry::unpack(e.pack()), Some(e));
        let named = Entry { interface: DEVICE, slot: 0x40 / 8, thread: 1, ms: 0 };
        assert_eq!(named.describe(), "ID3D12Device11::CreateCommandQueue (0x40)");
    }

    #[test]
    fn stall_is_30_s_since_the_last_present_or_creation() {
        assert!(!stalled(29_999, 0, None, STALL_MS));
        assert!(stalled(30_000, 0, None, STALL_MS));
        assert!(!stalled(40_000, 0, Some(15_000), STALL_MS));
        assert!(stalled(45_000, 0, Some(15_000), STALL_MS));
    }

    #[test]
    fn the_guard_fires_once_per_gap() {
        let mut g = Guard::default();
        assert!(!g.tick(false));
        assert!(g.tick(true));
        assert!(!g.tick(true));
        assert!(!g.tick(false));
        assert!(g.tick(true));
    }

    #[test]
    fn unfilled_calls_are_counted_by_slot_and_listed_most_called_first() {
        // Slots no other test touches: interface FENCE, slots 150 and 151.
        let before = |slot| {
            unfilled_top(usize::MAX)
                .iter()
                .find(|e| e.0 == crate::object::FENCE && e.1 == slot)
                .map_or(0, |e| e.2)
        };
        let (a, b) = (before(150), before(151));
        for _ in 0..5 {
            count_unfilled(crate::object::FENCE, 150);
        }
        count_unfilled(crate::object::FENCE, 151);
        // Out of range counts nothing and does not panic.
        count_unfilled(99, 0);
        count_unfilled(crate::object::FENCE, crate::object::TABLE_SLOTS);
        assert_eq!(before(150), a + 5);
        assert_eq!(before(151), b + 1);
        let top = unfilled_top(usize::MAX);
        assert!(top.windows(2).all(|w| w[0].2 >= w[1].2));
        assert!(unfilled_top(1).len() <= 1);
        let lines = unfilled_report("test");
        assert!(lines[0].contains("unfilled calls (test)"));
        assert!(lines.len() <= 1 + UNFILLED_TOP);
        assert!(lines.iter().any(|l| l.contains(" x ID3D12Fence")));
    }

    #[test]
    fn the_report_lists_the_calls() {
        let ring = CallRing::new();
        ring.note(Entry { interface: QUEUE, slot: 0x80 / 8, thread: 2, ms: 1500 });
        let lines = stall_report(&ring, 31_000);
        assert!(lines[0].contains("no Present for 30 s"));
        assert!(lines.last().unwrap().contains("ID3D12CommandQueue::Signal (0x80)"));
        assert!(lines.last().unwrap().contains("+1.500s thread 2"));
    }
}
