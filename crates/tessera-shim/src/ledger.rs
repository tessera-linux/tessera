//! The wait-and-time ledger: where a frame's wall time goes, as far as the shim and the facade can see it.
//!
//! Design (docs/research/28-frame-brake.md section 3):
//!
//! - Every thread that enters the shim owns a [`Local`]: plain atomic counters that only that thread writes (a relaxed load and
//!   store, no locked instruction, no lock). The `Local`s are registered once, at the thread's first use, in an append-only
//!   list. The presenting thread reads all of them at each Present ([`present`]), takes the difference to the last reading
//!   and adds it to the period under way. A line is written every 60 Presents.
//! - A blocking entry (`WaitFrameEventX`, `Present`, `Execute`, ...) is timed with a [`Scope`]. Only the outermost scope of a
//!   thread records time, so nothing is counted twice; calls are always counted. The two hot categories (list recording calls,
//!   descriptor view definitions, hundreds of thousands a frame) count every call but read the clock for one call in 16 and
//!   scale it: their time is an estimate, their counts are exact.
//! - The shim's mutexes are [`Tracked`]: a lock that is free costs one `try_lock`; a lock that is not free is timed, and the
//!   wait is added to the lock's counters and to the scope it happened in (`lock wait` in the line).
//! - The facade's `timeline::span` family and its wrappers of the title's kernel32 waits record here by name ([`span`]).
//!
//! "Unaccounted" is the frame time minus what the presenting thread spent inside any scope or span (see [`Frames`]).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A category of work the ledger times.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub(crate) enum Cat {
    FrameWait,
    FrameSchedule,
    Present,
    Signal,
    QueueWait,
    FenceWait,
    Execute,
    Resource,
    Pipeline,
    PageMappings,
    Recording,
    View,
    /// A bottom-of-pipe write, usually inside `Execute`.
    Stores,
    /// The protection query and range check in a guarded store.
    StoreQuery,
    /// The guarded interlocked exchange.
    StoreExchange,
    /// The facade's pool bridge handling a title-memory notice (`TESSERA_POOL_XMEM=1`); timed inside whatever else the thread is in.
    PoolBridge,
}

pub(crate) const NCAT: usize = 16;

impl Cat {
    const ALL: [Cat; NCAT] = [
        Cat::FrameWait,
        Cat::FrameSchedule,
        Cat::Present,
        Cat::Signal,
        Cat::QueueWait,
        Cat::FenceWait,
        Cat::Execute,
        Cat::Resource,
        Cat::Pipeline,
        Cat::PageMappings,
        Cat::Recording,
        Cat::View,
        Cat::Stores,
        Cat::StoreQuery,
        Cat::StoreExchange,
        Cat::PoolBridge,
    ];

    fn name(self) -> &'static str {
        match self {
            Cat::FrameWait => "WaitFrameEventX",
            Cat::FrameSchedule => "ScheduleFrameEventX",
            Cat::Present => "Present",
            Cat::Signal => "Signal",
            Cat::QueueWait => "queue Wait",
            Cat::FenceWait => "fence wait",
            Cat::Execute => "Execute",
            Cat::Resource => "resource creation",
            Cat::Pipeline => "pipeline creation",
            Cat::PageMappings => "CopyPageMappingsBatchX",
            Cat::Recording => "recording",
            Cat::View => "descriptor views",
            Cat::Stores => "bottom-of-pipe stores",
            Cat::StoreQuery => "guarded store VirtualQuery",
            Cat::StoreExchange => "guarded store exchange",
            Cat::PoolBridge => "pool bridge",
        }
    }

    /// The categories whose calls are too many to read the clock for each one.
    fn sampled(self) -> bool {
        matches!(self, Cat::Recording | Cat::View)
    }

    /// Timed whatever else the thread is in, and left out of the sum of the presenting thread's scopes.
    fn inner(self) -> bool {
        matches!(self, Cat::Stores | Cat::StoreQuery | Cat::StoreExchange | Cat::PoolBridge)
    }
}

/// One call in this many reads the clock in a sampled category.
const SAMPLE: u64 = 16;

/// A lock of the shim, named for the ledger.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub(crate) enum LockId {
    State,
    Order,
    Completions,
    Pacer,
    Fence,
    Answers,
    MemoryRing,
    Logger,
}

pub(crate) const NLOCK: usize = 8;

impl LockId {
    const ALL: [LockId; NLOCK] = [
        LockId::State,
        LockId::Order,
        LockId::Completions,
        LockId::Pacer,
        LockId::Fence,
        LockId::Answers,
        LockId::MemoryRing,
        LockId::Logger,
    ];

    fn name(self) -> &'static str {
        match self {
            LockId::State => "definitions",
            LockId::Order => "submission order",
            LockId::Completions => "completions",
            LockId::Pacer => "frame clock",
            LockId::Fence => "fence",
            LockId::Answers => "texture answers",
            LockId::MemoryRing => "memory ring",
            LockId::Logger => "logger",
        }
    }
}

/// Names a span can have per thread. A thread that meets more names than this counts the rest under "other spans".
const NSPAN: usize = 24;

struct SpanSlot {
    // A static string's pointer and length; the pointer is stored last, so a reader that sees it sees the length.
    ptr: AtomicUsize,
    len: AtomicUsize,
    ns: AtomicU64,
    calls: AtomicU64,
}

/// What one thread has counted. Only the owning thread writes; any thread may read.
pub(crate) struct Local {
    ns: [AtomicU64; NCAT],
    calls: [AtomicU64; NCAT],
    longest: [AtomicU64; NCAT],
    lock_in: [AtomicU64; NCAT],
    lock_ns: [AtomicU64; NLOCK],
    lock_waits: [AtomicU64; NLOCK],
    bytes: AtomicU64,
    kind_calls: [AtomicU64; 3],
    kind_ns: [AtomicU64; 3],
    spans: [SpanSlot; NSPAN],
    other_span_ns: AtomicU64,
    other_span_calls: AtomicU64,
}

/// The owner's only write: no locked instruction, since nobody else writes.
#[inline(always)]
fn bump(counter: &AtomicU64, by: u64) {
    counter.store(counter.load(Relaxed).wrapping_add(by), Relaxed);
}

impl Local {
    fn new() -> Self {
        Self {
            ns: Default::default(),
            calls: Default::default(),
            longest: Default::default(),
            lock_in: Default::default(),
            lock_ns: Default::default(),
            lock_waits: Default::default(),
            bytes: AtomicU64::new(0),
            kind_calls: Default::default(),
            kind_ns: Default::default(),
            spans: std::array::from_fn(|_| SpanSlot {
                ptr: AtomicUsize::new(0),
                len: AtomicUsize::new(0),
                ns: AtomicU64::new(0),
                calls: AtomicU64::new(0),
            }),
            other_span_ns: AtomicU64::new(0),
            other_span_calls: AtomicU64::new(0),
        }
    }

    fn span_slot(&self, name: &'static str) -> Option<&SpanSlot> {
        for slot in &self.spans {
            let ptr = slot.ptr.load(std::sync::atomic::Ordering::Acquire);
            if ptr == 0 {
                // Free: this thread claims it (only the owner claims).
                slot.len.store(name.len(), Relaxed);
                slot.ptr.store(name.as_ptr() as usize, std::sync::atomic::Ordering::Release);
                return Some(slot);
            }
            if ptr == name.as_ptr() as usize && slot.len.load(Relaxed) == name.len() {
                return Some(slot);
            }
        }
        // Equal text at another address (a name from another crate's constant): look by content.
        self.spans.iter().find(|s| span_name(s).is_some_and(|n| n == name))
    }

    fn read(&self) -> Totals {
        let mut t = Totals::default();
        for i in 0..NCAT {
            t.ns[i] = self.ns[i].load(Relaxed);
            t.calls[i] = self.calls[i].load(Relaxed);
            t.lock_in[i] = self.lock_in[i].load(Relaxed);
        }
        for i in 0..NLOCK {
            t.lock_ns[i] = self.lock_ns[i].load(Relaxed);
            t.lock_waits[i] = self.lock_waits[i].load(Relaxed);
        }
        for i in 0..3 {
            t.kind_calls[i] = self.kind_calls[i].load(Relaxed);
            t.kind_ns[i] = self.kind_ns[i].load(Relaxed);
        }
        t.bytes = self.bytes.load(Relaxed);
        for slot in &self.spans {
            if let Some(name) = span_name(slot) {
                t.spans.push((name, slot.ns.load(Relaxed), slot.calls.load(Relaxed)));
            }
        }
        if self.other_span_calls.load(Relaxed) != 0 {
            t.spans.push(("other spans", self.other_span_ns.load(Relaxed), self.other_span_calls.load(Relaxed)));
        }
        t
    }
}

fn span_name(slot: &SpanSlot) -> Option<&'static str> {
    let ptr = slot.ptr.load(std::sync::atomic::Ordering::Acquire);
    if ptr == 0 {
        return None;
    }
    let len = slot.len.load(Relaxed);
    // SAFETY: the pointer and length are those of a `&'static str` that the owner stored (length first, pointer last).
    Some(unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr as *const u8, len)) })
}

/// A snapshot of counters (one thread's, or a sum).
#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct Totals {
    pub(crate) ns: [u64; NCAT],
    pub(crate) calls: [u64; NCAT],
    pub(crate) lock_in: [u64; NCAT],
    pub(crate) lock_ns: [u64; NLOCK],
    pub(crate) lock_waits: [u64; NLOCK],
    pub(crate) bytes: u64,
    pub(crate) kind_calls: [u64; 3],
    pub(crate) kind_ns: [u64; 3],
    pub(crate) spans: Vec<(&'static str, u64, u64)>,
}

impl Totals {
    /// `self - before`, counter by counter (counters only grow).
    pub(crate) fn since(&self, before: &Totals) -> Totals {
        let mut t = self.clone();
        for i in 0..NCAT {
            t.ns[i] -= before.ns[i].min(t.ns[i]);
            t.calls[i] -= before.calls[i].min(t.calls[i]);
            t.lock_in[i] -= before.lock_in[i].min(t.lock_in[i]);
        }
        for i in 0..NLOCK {
            t.lock_ns[i] -= before.lock_ns[i].min(t.lock_ns[i]);
            t.lock_waits[i] -= before.lock_waits[i].min(t.lock_waits[i]);
        }
        for i in 0..3 {
            t.kind_calls[i] -= before.kind_calls[i].min(t.kind_calls[i]);
            t.kind_ns[i] -= before.kind_ns[i].min(t.kind_ns[i]);
        }
        t.bytes -= before.bytes.min(t.bytes);
        for s in &mut t.spans {
            if let Some(b) = before.spans.iter().find(|b| b.0 == s.0) {
                s.1 -= b.1.min(s.1);
                s.2 -= b.2.min(s.2);
            }
        }
        t
    }

    fn add(&mut self, other: &Totals) {
        for i in 0..NCAT {
            self.ns[i] += other.ns[i];
            self.calls[i] += other.calls[i];
            self.lock_in[i] += other.lock_in[i];
        }
        for i in 0..NLOCK {
            self.lock_ns[i] += other.lock_ns[i];
            self.lock_waits[i] += other.lock_waits[i];
        }
        for i in 0..3 {
            self.kind_calls[i] += other.kind_calls[i];
            self.kind_ns[i] += other.kind_ns[i];
        }
        self.bytes += other.bytes;
        for s in &other.spans {
            match self.spans.iter_mut().find(|m| m.0 == s.0) {
                Some(m) => {
                    m.1 += s.1;
                    m.2 += s.2;
                }
                None => self.spans.push(*s),
            }
        }
    }
}

static REGISTRY: Mutex<Vec<Arc<Local>>> = Mutex::new(Vec::new());

fn register() -> Arc<Local> {
    let local = Arc::new(Local::new());
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).push(local.clone());
    local
}

thread_local! {
    static LOCAL: Arc<Local> = register();
    /// 1 while this thread is inside a timed scope.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// The category of the timed scope this thread is in (`usize::MAX`: none).
    static CURRENT: Cell<usize> = const { Cell::new(usize::MAX) };
    static SAMPLER: Cell<u64> = const { Cell::new(0) };
}

fn with<R>(f: impl FnOnce(&Local) -> R) -> Option<R> {
    LOCAL.try_with(|l| f(l)).ok()
}

/// A timed entry into the shim. Dropping it adds its time to its category (when it is the outermost one on the thread).
pub(crate) struct Scope {
    cat: Cat,
    start: Option<Instant>,
    kind: Option<usize>,
}

/// Counts a call of `cat` and times it until the result is dropped.
#[must_use]
pub(crate) fn scope(cat: Cat) -> Scope {
    let i = cat as usize;
    let _ = with(|l| bump(&l.calls[i], 1));
    let timed = (cat.inner() || DEPTH.try_with(|d| d.get() == 0).unwrap_or(false))
        && (!cat.sampled()
            || SAMPLER
                .try_with(|s| {
                    let n = s.get();
                    s.set(n.wrapping_add(1));
                    n % SAMPLE == 0
                })
                .unwrap_or(false));
    if timed && !cat.inner() {
        let _ = DEPTH.try_with(|d| d.set(1));
        let _ = CURRENT.try_with(|c| c.set(i));
    }
    Scope { cat, start: timed.then(Instant::now), kind: None }
}

impl Scope {
    /// Names the event kind of a frame-event wait (0 origin, 1 vblank, 2 flip, later kinds count as 2).
    pub(crate) fn kind(mut self, kind: u32) -> Self {
        self.kind = Some((kind as usize).min(2));
        self
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let i = self.cat as usize;
        if let Some(k) = self.kind {
            let _ = with(|l| bump(&l.kind_calls[k], 1));
        }
        let Some(start) = self.start else { return };
        let ns = start.elapsed().as_nanos() as u64;
        let scaled = if self.cat.sampled() { ns * SAMPLE } else { ns };
        if !self.cat.inner() {
            let _ = DEPTH.try_with(|d| d.set(0));
            let _ = CURRENT.try_with(|c| c.set(usize::MAX));
        }
        let _ = with(|l| {
            bump(&l.ns[i], scaled);
            if ns > l.longest[i].load(Relaxed) {
                l.longest[i].store(ns, Relaxed);
            }
            if let Some(k) = self.kind {
                bump(&l.kind_ns[k], scaled);
            }
        });
    }
}

/// Words appended to a list's recording: counted in bytes.
pub(crate) fn recorded(words: usize) {
    let _ = with(|l| bump(&l.bytes, words as u64 * 8));
}

fn lock_waited(id: LockId, ns: u64) {
    let _ = with(|l| {
        bump(&l.lock_ns[id as usize], ns);
        bump(&l.lock_waits[id as usize], 1);
        let cur = CURRENT.try_with(Cell::get).unwrap_or(usize::MAX);
        if cur < NCAT {
            bump(&l.lock_in[cur], ns);
        }
    });
}

/// A mutex that times the waits for it. A free lock costs one `try_lock`.
pub(crate) struct Tracked<T> {
    id: LockId,
    inner: Mutex<T>,
}

impl<T> Tracked<T> {
    pub(crate) const fn new(id: LockId, value: T) -> Self {
        Self { id, inner: Mutex::new(value) }
    }

    /// Locks (a poisoned lock is taken over: a panic elsewhere must not stop the title). The wait is timed when the lock is not free.
    pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
        match self.inner.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let start = Instant::now();
                let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                lock_waited(self.id, start.elapsed().as_nanos() as u64);
                guard
            }
        }
    }
}

impl<T: Default> Tracked<T> {
    pub(crate) fn with_default(id: LockId) -> Self {
        Self::new(id, T::default())
    }
}

/// A span named by the caller (the HLE's `timeline::span`, the facade's wrappers of the title's waits): the time from here until
/// the guard is dropped, under `name`, on this thread.
pub struct SpanGuard {
    name: &'static str,
    start: Instant,
    /// For a wait made on the presenting thread: what it waited on (an opaque key such as a handle value, 0 for none) and its class.
    detail: Option<(usize, u8)>,
    /// A poll: only its detail is recorded, not a span (a poll is passed through and is not part of the spans sum).
    poll: bool,
}

/// Begins a span.
#[must_use]
pub fn span(name: &'static str) -> SpanGuard {
    SpanGuard { name, start: Instant::now(), detail: None, poll: false }
}

/// Begins the span of a wait made by the facade's wrapper. Call it only when [`on_presenter`] is true (the detail is kept for the
/// presenting thread only). `key` is what is waited on (a handle value; 0 for nothing), `class` is a [`wait_class`] or
/// [`sleep_class`]. With `poll` the call is timed into the detail table but not into the spans.
#[must_use]
pub fn wait_span(name: &'static str, key: usize, class: u8, poll: bool) -> SpanGuard {
    SpanGuard { name, start: Instant::now(), detail: Some((key, class)), poll }
}

impl SpanGuard {
    /// Ends this span and begins another under `name` (the HLE's `Span::next`).
    pub fn next(&mut self, name: &'static str) {
        self.finish();
        self.name = name;
        self.detail = None;
        self.poll = false;
        self.start = Instant::now();
    }

    fn finish(&self) {
        let ns = self.start.elapsed().as_nanos() as u64;
        if !self.poll {
            let _ = with(|l| match l.span_slot(self.name) {
                Some(slot) => {
                    bump(&slot.ns, ns);
                    bump(&slot.calls, 1);
                }
                None => {
                    bump(&l.other_span_ns, ns);
                    bump(&l.other_span_calls, 1);
                }
            });
        }
        if let Some((key, class)) = self.detail {
            record_wait(self.name, key, class, ns);
        }
    }
}

impl Drop for SpanGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

/// `(nanoseconds, calls)` of the span `name` on this thread so far. For tests of code that records spans.
#[doc(hidden)]
pub fn this_thread_span(name: &str) -> Option<(u64, u64)> {
    with(|l| l.read().spans.iter().find(|s| s.0 == name).map(|s| (s.1, s.2))).flatten()
}

/// The thread that made the last Present (an id from [`my_id`]; 0 before the first). Only that thread keeps the per-handle detail
/// of its waits; every other thread pays one relaxed load and a thread-local read to find out it is not the one.
static PRESENTER: AtomicUsize = AtomicUsize::new(0);
static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static MY_ID: Cell<usize> = const { Cell::new(0) };
    static PWAITS: RefCell<PresenterWaits> = RefCell::new(PresenterWaits::default());
}

fn my_id() -> usize {
    MY_ID
        .try_with(|c| {
            if c.get() == 0 {
                c.set(NEXT_ID.fetch_add(1, Relaxed) + 1);
            }
            c.get()
        })
        .unwrap_or(0)
}

/// This thread's small ledger id (1, 2, ... in order of first use). Not the operating system's thread id.
pub fn thread_id() -> usize {
    my_id()
}

/// The ledger id of the presenting thread; 0 before the first Present.
pub fn presenter_id() -> usize {
    PRESENTER.load(Relaxed)
}

/// The name of the shim scope this thread is in now, or `none`. Only an outermost scope that is being timed counts: a sampled
/// scope that this call was not sampled for reads as `none`.
pub fn current_scope_name() -> &'static str {
    match CURRENT.try_with(Cell::get) {
        Ok(i) if i < NCAT => Cat::ALL[i].name(),
        _ => "none",
    }
}

/// True on the thread that made the last Present.
#[inline]
pub fn on_presenter() -> bool {
    let p = PRESENTER.load(Relaxed);
    p != 0 && my_id() == p
}

/// The wait classes of the detail table. 0 to 2 are for waits on handles and addresses (by time-out), 3 to 8 for `Sleep` (by the
/// requested duration).
pub const CLASS_NAMES: [&str; 9] = ["zero", "finite", "infinite", "sleep0", "sleep1ms", "sleep2-4ms", "sleep5-16ms", "sleep17-33ms", "sleep34ms+"];

/// Class of a time-out in milliseconds: 0 zero, 1 finite, 2 infinite.
pub fn wait_class(ms: u32) -> u8 {
    match ms {
        0 => 0,
        u32::MAX => 2,
        _ => 1,
    }
}

/// Class of a `Sleep` of `ms` milliseconds (3 to 8).
pub fn sleep_class(ms: u32) -> u8 {
    match ms {
        0 => 3,
        1 => 4,
        2..=4 => 5,
        5..=16 => 6,
        17..=33 => 7,
        _ => 8,
    }
}

/// A class that is a poll (never blocks).
fn class_is_poll(class: u8) -> bool {
    class == 0 || class == 3
}

/// Distinct (kind, handle, class) entries kept per period; the rest go to one "other" entry.
const MAX_WAIT_ENTRIES: usize = 64;
/// Distinct handle values numbered per run.
const MAX_HANDLES: usize = 4096;
/// Handle index of "no handle" (a `Sleep`) and of a handle past [`MAX_HANDLES`].
const NO_HANDLE: u32 = u32::MAX;

/// What the presenting thread waited on: one entry per (call kind, handle index, class).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WaitEntry {
    pub(crate) name: &'static str,
    pub(crate) handle: u32,
    pub(crate) class: u8,
    pub(crate) ns: u64,
    pub(crate) calls: u64,
}

#[derive(Default)]
struct PresenterWaits {
    /// Handle value to index, in order of first sight, for the whole run.
    index: HashMap<usize, u32>,
    values: Vec<usize>,
    entries: Vec<WaitEntry>,
    other: (u64, u64),
}

impl PresenterWaits {
    fn handle_index(&mut self, key: usize) -> u32 {
        if key == 0 {
            return NO_HANDLE;
        }
        if let Some(i) = self.index.get(&key) {
            return *i;
        }
        if self.values.len() >= MAX_HANDLES {
            return NO_HANDLE;
        }
        let i = self.values.len() as u32;
        self.index.insert(key, i);
        self.values.push(key);
        i
    }

    fn record(&mut self, name: &'static str, key: usize, class: u8, ns: u64) {
        let handle = self.handle_index(key);
        if let Some(e) = self.entries.iter_mut().find(|e| e.handle == handle && e.class == class && e.name == name) {
            e.ns += ns;
            e.calls += 1;
        } else if self.entries.len() < MAX_WAIT_ENTRIES {
            self.entries.push(WaitEntry { name, handle, class, ns, calls: 1 });
        } else {
            self.other.0 += ns;
            self.other.1 += 1;
        }
    }
}

fn record_wait(name: &'static str, key: usize, class: u8, ns: u64) {
    if !on_presenter() {
        return;
    }
    let _ = PWAITS.try_with(|w| {
        if let Ok(mut w) = w.try_borrow_mut() {
            w.record(name, key, class, ns);
        }
    });
}

/// Empties the calling thread's table of waits (the presenting thread's, at its Present): the entries, the "other" sum and the
/// handle values by index.
fn take_waits() -> (Vec<WaitEntry>, (u64, u64), Vec<usize>) {
    PWAITS
        .try_with(|w| match w.try_borrow_mut() {
            Ok(mut w) => (std::mem::take(&mut w.entries), std::mem::take(&mut w.other), w.values.clone()),
            Err(_) => Default::default(),
        })
        .unwrap_or_default()
}

/// Makes the calling thread the presenting one (tests of the wrappers).
#[doc(hidden)]
pub fn become_presenter() {
    PRESENTER.store(my_id(), Relaxed);
}

/// `(call kind, handle index, class, ns, calls)` kept so far on this thread (tests of the wrappers).
#[doc(hidden)]
pub fn this_thread_waits() -> Vec<(&'static str, u32, u8, u64, u64)> {
    PWAITS.try_with(|w| w.borrow().entries.iter().map(|e| (e.name, e.handle, e.class, e.ns, e.calls)).collect()).unwrap_or_default()
}

/// Spans whose name begins with this are the title's own waits in kernel32 (the facade's wrappers): reported apart.
pub const TITLE_WAIT_PREFIX: &str = "kernel32 ";

/// Entries of the wait detail printed per period.
const TOP_DETAIL: usize = 6;

/// Presents per ledger line.
pub(crate) const PERIOD: u64 = 60;

/// The figures of the last finished period, for the periodic Present line: bytes recorded and views defined per frame.
static LAST_RECORDED_PER_FRAME: AtomicU64 = AtomicU64::new(0);
static LAST_VIEWS_PER_FRAME: AtomicU64 = AtomicU64::new(0);

/// `recorded <KiB> KiB/frame, <n> descriptor views/frame` of the last finished period, for the memory line.
pub(crate) fn recorded_line() -> String {
    format!(
        "recorded last period {} KiB/frame, {} descriptor views/frame",
        LAST_RECORDED_PER_FRAME.load(Relaxed) >> 10,
        LAST_VIEWS_PER_FRAME.load(Relaxed)
    )
}

/// The frames of the period under way.
pub(crate) struct Frames {
    /// Totals of each registered `Local` at the last reading (same order as the registry).
    seen: Vec<Totals>,
    /// The sum over all threads, and over the presenting thread, in this period.
    all: Totals,
    mine: Totals,
    /// Threads that recorded list calls in this period.
    recording_threads: Vec<bool>,
    presents: u64,
    last_present: Option<Instant>,
    period_start: Option<Instant>,
    longest_frame: Duration,
    shortest_frame: Duration,
    total_present_count: u64,
    /// What the presenting thread waited on in this period, merged by (kind, handle, class), and the handle values by index.
    waits: Vec<WaitEntry>,
    waits_other: (u64, u64),
    handle_values: Vec<usize>,
}

impl Frames {
    pub(crate) const fn new() -> Self {
        Self {
            seen: Vec::new(),
            all: Totals { ns: [0; NCAT], calls: [0; NCAT], lock_in: [0; NCAT], lock_ns: [0; NLOCK], lock_waits: [0; NLOCK], bytes: 0, kind_calls: [0; 3], kind_ns: [0; 3], spans: Vec::new() },
            mine: Totals { ns: [0; NCAT], calls: [0; NCAT], lock_in: [0; NCAT], lock_ns: [0; NLOCK], lock_waits: [0; NLOCK], bytes: 0, kind_calls: [0; 3], kind_ns: [0; 3], spans: Vec::new() },
            recording_threads: Vec::new(),
            presents: 0,
            last_present: None,
            period_start: None,
            longest_frame: Duration::ZERO,
            shortest_frame: Duration::MAX,
            total_present_count: 0,
            waits: Vec::new(),
            waits_other: (0, 0),
            handle_values: Vec::new(),
        }
    }

    /// One Present at `now`, made by the calling thread. Returns the ledger line at every [`PERIOD`]th.
    pub(crate) fn present(&mut self, now: Instant) -> Option<String> {
        let me = LOCAL.try_with(Arc::clone).ok();
        PRESENTER.store(my_id(), Relaxed);
        let (entries, other, values) = take_waits();
        for e in entries {
            match self.waits.iter_mut().find(|m| m.handle == e.handle && m.class == e.class && m.name == e.name) {
                Some(m) => {
                    m.ns += e.ns;
                    m.calls += e.calls;
                }
                None => self.waits.push(e),
            }
        }
        self.waits_other.0 += other.0;
        self.waits_other.1 += other.1;
        if values.len() > self.handle_values.len() {
            self.handle_values = values;
        }
        let locals: Vec<Arc<Local>> = REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if self.seen.len() < locals.len() {
            self.seen.resize(locals.len(), Totals::default());
            self.recording_threads.resize(locals.len(), false);
        }
        for (i, local) in locals.iter().enumerate() {
            let cur = local.read();
            let delta = cur.since(&self.seen[i]);
            self.seen[i] = cur;
            if delta.calls[Cat::Recording as usize] != 0 {
                self.recording_threads[i] = true;
            }
            self.all.add(&delta);
            if me.as_ref().is_some_and(|m| Arc::ptr_eq(m, local)) {
                self.mine.add(&delta);
            }
        }
        let Some(before) = self.last_present else {
            // The first Present only starts the clock: what came before it (the boot) belongs to no frame.
            self.all = Totals::default();
            self.mine = Totals::default();
            self.waits.clear();
            self.waits_other = (0, 0);
            self.recording_threads.iter_mut().for_each(|b| *b = false);
            self.last_present = Some(now);
            self.period_start = Some(now);
            return None;
        };
        let frame = now.saturating_duration_since(before);
        self.longest_frame = self.longest_frame.max(frame);
        self.shortest_frame = self.shortest_frame.min(frame);
        self.last_present = Some(now);
        self.presents += 1;
        self.total_present_count += 1;
        if self.presents < PERIOD {
            return None;
        }
        let wall = now.saturating_duration_since(self.period_start.unwrap_or(now));
        let line = self.line(wall);
        self.all = Totals::default();
        self.mine = Totals::default();
        self.waits.clear();
        self.waits_other = (0, 0);
        self.recording_threads.iter_mut().for_each(|b| *b = false);
        self.presents = 0;
        self.period_start = Some(now);
        self.longest_frame = Duration::ZERO;
        self.shortest_frame = Duration::MAX;
        Some(line)
    }

    /// The ledger line for the period just ended; `wall` is the time from its start to its last Present.
    fn line(&self, wall: Duration) -> String {
        let n = self.presents as f64;
        let ms = |ns: u64| ns as f64 / 1e6 / n;
        let per = |x: u64| x as f64 / n;
        let frame_ms = wall.as_secs_f64() * 1e3 / n;
        LAST_RECORDED_PER_FRAME.store((self.all.bytes as f64 / n) as u64, Relaxed);
        LAST_VIEWS_PER_FRAME.store((self.all.calls[Cat::View as usize] as f64 / n) as u64, Relaxed);

        // The categories other than the two sampled ones go first, sorted by time; each says its calls, longest call is not in the
        // line (the period's longest frame is).
        let mut items: Vec<(u64, String)> = Vec::new();
        for cat in Cat::ALL {
            let i = cat as usize;
            let (ns, calls) = (self.all.ns[i], self.all.calls[i]);
            if calls == 0 {
                continue;
            }
            let s = if cat == Cat::Recording {
                let threads = self.recording_threads.iter().filter(|b| **b).count();
                format!(
                    "recording {:.1} ms summed over {threads} threads ({:.0} calls, {:.0} KiB; estimate from 1 call in {SAMPLE})",
                    ms(ns),
                    per(calls),
                    self.all.bytes as f64 / n / 1024.0
                )
            } else if cat == Cat::View {
                format!("descriptor views {:.1} ms summed over threads ({:.0} calls; estimate from 1 call in {SAMPLE})", ms(ns), per(calls))
            } else if cat == Cat::FrameWait {
                format!(
                    "{} {:.1} ms ({:.1} calls; origin {:.1} ms {:.1} calls, vblank {:.1} ms {:.1} calls, flip {:.1} ms {:.1} calls)",
                    cat.name(),
                    ms(ns),
                    per(calls),
                    ms(self.all.kind_ns[0]),
                    per(self.all.kind_calls[0]),
                    ms(self.all.kind_ns[1]),
                    per(self.all.kind_calls[1]),
                    ms(self.all.kind_ns[2]),
                    per(self.all.kind_calls[2])
                )
            } else {
                let lock = self.all.lock_in[i];
                format!(
                    "{} {:.1} ms ({:.1} calls{})",
                    cat.name(),
                    ms(ns),
                    per(calls),
                    if lock > 0 { format!(", lock wait {:.1}", ms(lock)) } else { String::new() }
                )
            };
            items.push((ns, s));
        }
        items.sort_by_key(|a| std::cmp::Reverse(a.0));

        type Span = (&'static str, u64, u64);
        let (mut hle, mut waits): (Vec<&Span>, Vec<&Span>) = self
            .all
            .spans
            .iter()
            .filter(|s| s.2 > 0)
            .partition(|s| !s.0.starts_with(TITLE_WAIT_PREFIX));
        hle.sort_by_key(|a| std::cmp::Reverse(a.1));
        waits.sort_by_key(|a| std::cmp::Reverse(a.1));
        let list = |v: &[&Span]| {
            if v.is_empty() {
                return "none".to_string();
            }
            v.iter()
                .map(|s| format!("{} {:.1} ms ({:.1} calls)", s.0.trim_start_matches(TITLE_WAIT_PREFIX), ms(s.1), per(s.2)))
                .collect::<Vec<_>>()
                .join(", ")
        };

        let mut locks: Vec<(u64, String)> = LockId::ALL
            .iter()
            .filter(|l| self.all.lock_waits[**l as usize] > 0)
            .map(|l| {
                let i = *l as usize;
                (self.all.lock_ns[i], format!("{} {:.2} ms ({:.1} waits)", l.name(), ms(self.all.lock_ns[i]), per(self.all.lock_waits[i])))
            })
            .collect();
        locks.sort_by_key(|a| std::cmp::Reverse(a.0));

        // On the presenting thread: what it spent inside scopes and spans. Spans nested in scopes are not counted twice because
        // the HLE's spans and the title's waits are never entered from inside a shim scope.
        let mine_scopes: u64 = Cat::ALL.iter().filter(|c| !c.inner()).map(|c| self.mine.ns[*c as usize]).sum();
        let mine_spans: u64 = self.mine.spans.iter().map(|s| s.1).sum();
        let accounted = (mine_scopes + mine_spans) as f64 / 1e6 / n;
        let unaccounted = (frame_ms - accounted).max(0.0);

        let mut line = format!(
            "tessera-shim: frame ledger: presents={} at={:.1}s; frame {:.1} ms avg (min {:.1}, max {:.1}); ",
            self.total_present_count,
            crate::diag::now_ms() as f64 / 1e3,
            frame_ms,
            if self.shortest_frame == Duration::MAX { 0.0 } else { self.shortest_frame.as_secs_f64() * 1e3 },
            self.longest_frame.as_secs_f64() * 1e3
        );
        let (sampled, timed): (Vec<_>, Vec<_>) = items.into_iter().partition(|(_, s)| s.starts_with("recording") || s.starts_with("descriptor views"));
        let parts: Vec<&str> = timed.iter().chain(sampled.iter()).map(|t| t.1.as_str()).collect();
        line.push_str(&format!("in {}", if parts.is_empty() { "nothing".to_string() } else { parts.join("; ") }));
        let _ = write!(
            line,
            "; HLE spans: {}; title waits (kernel32, all threads): {}; shim locks waited for: {}; on the presenting thread: shim {:.1} ms + spans and waits {:.1} ms; unaccounted (frame time minus the presenting thread's scopes and spans: the title's own work on it, and waits outside us) {:.1} ms",
            list(&hle),
            list(&waits),
            if locks.is_empty() { "none".to_string() } else { locks.iter().map(|l| l.1.as_str()).collect::<Vec<_>>().join(", ") },
            mine_scopes as f64 / 1e6 / n,
            mine_spans as f64 / 1e6 / n,
            unaccounted
        );
        // The presenting thread by name: every span (the HLE's and the title's kernel32 waits) and the detail of its waits.
        let mut mine_spans_named: Vec<&Span> = self.mine.spans.iter().filter(|s| s.2 > 0).collect();
        mine_spans_named.sort_by_key(|a| std::cmp::Reverse(a.1));
        let mut detail: Vec<&WaitEntry> = self.waits.iter().collect();
        detail.sort_by_key(|e| std::cmp::Reverse(e.ns));
        let handle_name = |h: u32| if h == NO_HANDLE { "none".to_string() } else { format!("h{h}") };
        let kind = |n: &str| n.trim_start_matches(TITLE_WAIT_PREFIX).to_string();
        let _ = write!(
            line,
            "; on the presenting thread by name: {}; its waits by what they waited on (top {} of {}): {}",
            if mine_spans_named.is_empty() {
                "no spans".to_string()
            } else {
                mine_spans_named.iter().map(|s| format!("{} {:.2} ms ({:.1} calls)", kind(s.0), ms(s.1), per(s.2))).collect::<Vec<_>>().join(", ")
            },
            detail.len().min(TOP_DETAIL),
            detail.len(),
            if detail.is_empty() {
                "none".to_string()
            } else {
                detail
                    .iter()
                    .take(TOP_DETAIL)
                    .map(|e| format!("{} {} {} {:.2} ms ({:.1} calls)", kind(e.name), handle_name(e.handle), CLASS_NAMES[e.class as usize], ms(e.ns), per(e.calls)))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
        // The same figures again for tools/run-summary.sh: `name=ms` (or `name#=calls`) per frame, spaces as underscores.
        let mut kv: Vec<(String, f64)> = vec![("frame".into(), frame_ms), ("unaccounted".into(), unaccounted), ("shim_on_presenting_thread".into(), mine_scopes as f64 / 1e6 / n), ("spans_on_presenting_thread".into(), mine_spans as f64 / 1e6 / n), ("recorded_KiB".into(), self.all.bytes as f64 / n / 1024.0)];
        for cat in Cat::ALL {
            let i = cat as usize;
            // The pool bridge is off by default; its keys appear only in a period in which it handled a notice.
            if cat == Cat::PoolBridge && self.all.calls[i] == 0 {
                continue;
            }
            kv.push((cat.name().to_string(), ms(self.all.ns[i])));
            kv.push((format!("{}#", cat.name()), per(self.all.calls[i])));
            if self.all.lock_in[i] > 0 {
                kv.push((format!("lock_in:{}", cat.name()), ms(self.all.lock_in[i])));
            }
        }
        for cat in [Cat::Execute, Cat::Stores, Cat::StoreQuery, Cat::StoreExchange, Cat::PageMappings, Cat::PoolBridge] {
            let i = cat as usize;
            if cat == Cat::PoolBridge && self.all.calls[i] == 0 {
                continue;
            }
            kv.push((format!("present_thread:{}", cat.name()), ms(self.mine.ns[i])));
            kv.push((format!("present_thread:{}#", cat.name()), per(self.mine.calls[i])));
        }
        for s in &mine_spans_named {
            let (what, name) = match s.0.strip_prefix(TITLE_WAIT_PREFIX) {
                Some(rest) => ("wait", rest),
                None => ("span", s.0),
            };
            kv.push((format!("present_thread:{what}:{name}"), ms(s.1)));
            kv.push((format!("present_thread:{what}:{name}#"), per(s.2)));
        }
        let polls: (u64, u64) = self.waits.iter().filter(|e| class_is_poll(e.class)).fold((0, 0), |a, e| (a.0 + e.ns, a.1 + e.calls));
        kv.push(("present_thread:polls".into(), ms(polls.0)));
        kv.push(("present_thread:polls#".into(), per(polls.1)));
        let mut seen_handles: Vec<u32> = Vec::new();
        for e in detail.iter().take(TOP_DETAIL) {
            let key = format!("present_thread:waitdetail:{}:{}:{}", kind(e.name), handle_name(e.handle), CLASS_NAMES[e.class as usize]);
            kv.push((key.clone(), ms(e.ns)));
            kv.push((format!("{key}#"), per(e.calls)));
            if e.handle != NO_HANDLE && !seen_handles.contains(&e.handle) {
                seen_handles.push(e.handle);
                if let Some(v) = self.handle_values.get(e.handle as usize) {
                    kv.push((format!("handle_value:h{}", e.handle), (*v & 0xff_ffff_ffff) as f64));
                    kv.push((format!("handle_count:h{}", e.handle), (*v >> 40) as f64));
                }
            }
        }
        if self.waits_other.1 > 0 {
            kv.push(("present_thread:waitdetail:other".into(), ms(self.waits_other.0)));
            kv.push(("present_thread:waitdetail:other#".into(), per(self.waits_other.1)));
        }
        for (i, name) in ["origin", "vblank", "flip"].iter().enumerate() {
            kv.push((format!("WaitFrameEventX:{name}"), ms(self.all.kind_ns[i])));
            kv.push((format!("WaitFrameEventX:{name}#"), per(self.all.kind_calls[i])));
        }
        for s in &hle {
            kv.push((format!("span:{}", s.0), ms(s.1)));
            kv.push((format!("span:{}#", s.0), per(s.2)));
        }
        for s in &waits {
            kv.push((format!("wait:{}", s.0.trim_start_matches(TITLE_WAIT_PREFIX)), ms(s.1)));
            kv.push((format!("wait:{}#", s.0.trim_start_matches(TITLE_WAIT_PREFIX)), per(s.2)));
        }
        for l in LockId::ALL {
            let i = l as usize;
            if self.all.lock_waits[i] > 0 {
                kv.push((format!("lock:{}", l.name()), ms(self.all.lock_ns[i])));
                kv.push((format!("lock:{}#", l.name()), per(self.all.lock_waits[i])));
            }
        }
        line.push_str(" | ");
        for (k, v) in kv {
            let _ = write!(line, "{}={v:.2} ", k.replace(' ', "_"));
        }
        line.truncate(line.trim_end().len());
        line
    }
}

static FRAMES: Mutex<Frames> = Mutex::new(Frames::new());

/// A Present was made (call it after its scope has ended): sums the threads and writes the ledger line every 60.
pub(crate) fn present() {
    let line = FRAMES.lock().unwrap_or_else(|e| e.into_inner()).present(Instant::now());
    if let Some(line) = line {
        crate::log::emit(&line);
        // Behind `TESSERA_SIGNAL_LOG=1`: who signalled the handles the presenting thread waits on, once per ledger period.
        crate::signals::report();
    }
}

#[cfg(test)]
pub(crate) fn thread_totals() -> Totals {
    with(Local::read).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The presenting thread is one global: the tests that name it run one at a time.
    static PRESENTER_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn a_free_lock_costs_nothing_and_a_contended_one_is_timed() {
        let lock = Arc::new(Tracked::new(LockId::Answers, 0u32));
        let before = thread_totals();
        {
            let _g = lock.lock();
        }
        assert_eq!(thread_totals().since(&before).lock_waits[LockId::Answers as usize], 0);
        let held = lock.lock();
        let other = lock.clone();
        let t = std::thread::spawn(move || {
            let _g = other.lock();
            thread_totals().lock_ns[LockId::Answers as usize]
        });
        std::thread::sleep(Duration::from_millis(30));
        drop(held);
        let waited = t.join().unwrap();
        assert!(waited >= 20_000_000, "the other thread's wait of about 30 ms was timed, got {waited} ns");
    }

    #[test]
    fn only_the_outermost_scope_records_time_and_lock_waits_are_credited_to_it() {
        let before = thread_totals();
        {
            let _outer = scope(Cat::Execute);
            std::thread::sleep(Duration::from_millis(5));
            let _inner = scope(Cat::Resource);
            std::thread::sleep(Duration::from_millis(5));
        }
        let d = thread_totals().since(&before);
        assert_eq!((d.calls[Cat::Execute as usize], d.calls[Cat::Resource as usize]), (1, 1), "both are counted");
        assert!(d.ns[Cat::Execute as usize] >= 9_000_000);
        assert_eq!(d.ns[Cat::Resource as usize], 0, "the inner one adds no time, it is inside the outer one");
    }

    #[test]
    fn guarded_store_phases_are_timed_without_double_counting_execute() {
        let before = thread_totals();
        {
            let _outer = scope(Cat::Execute);
            let _store = scope(Cat::Stores);
            for phase in [Cat::StoreQuery, Cat::StoreExchange] {
                let _phase = scope(phase);
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let d = thread_totals().since(&before);
        let execute = d.ns[Cat::Execute as usize];
        let stores = d.ns[Cat::Stores as usize];
        let query = d.ns[Cat::StoreQuery as usize];
        let exchange = d.ns[Cat::StoreExchange as usize];
        assert!(query >= 1_000_000 && exchange >= 1_000_000);
        assert!(execute >= stores && stores >= query + exchange);
        for cat in [Cat::Execute, Cat::Stores, Cat::StoreQuery, Cat::StoreExchange] {
            assert_eq!(d.calls[cat as usize], 1);
        }
        let frames = Frames { presents: 1, all: d.clone(), mine: d, ..Frames::new() };
        let line = frames.line(Duration::from_nanos(execute) + Duration::from_millis(10));
        assert!(line.contains(&format!("shim_on_presenting_thread={:.2}", execute as f64 / 1e6)));
        assert!(line.contains("unaccounted=10.00"));
    }

    #[test]
    fn sampled_categories_count_every_call_and_time_one_in_sixteen() {
        let before = thread_totals();
        for _ in 0..160 {
            let _s = scope(Cat::Recording);
            recorded(3);
        }
        let d = thread_totals().since(&before);
        assert_eq!(d.calls[Cat::Recording as usize], 160);
        assert_eq!(d.bytes, 160 * 24);
    }

    #[test]
    fn waits_are_split_by_handle_and_class_on_the_presenting_thread_only() {
        let _one = PRESENTER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut frames = Frames::new();
        let t0 = Instant::now();
        assert!(frames.present(t0).is_none(), "the first present makes this thread the presenting one");
        assert!(on_presenter());
        // Another thread keeps nothing.
        let other = std::thread::spawn(|| {
            assert!(!on_presenter());
            let _w = wait_span("kernel32 WaitForSingleObject", 0x1c4, wait_class(u32::MAX), false);
            this_thread_waits().len()
        })
        .join()
        .unwrap();
        assert_eq!(other, 0);
        let mut line = None;
        for k in 1..=PERIOD {
            for (name, key, class) in [
                ("kernel32 WaitForSingleObject", 0x1c4usize, wait_class(u32::MAX)),
                ("kernel32 WaitForSingleObject", 0x1c4, wait_class(u32::MAX)),
                ("kernel32 WaitForSingleObject", 0x2f0, wait_class(100)),
                ("kernel32 Sleep", 0, sleep_class(3)),
            ] {
                let _w = wait_span(name, key, class, false);
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(wait_span("kernel32 WaitForSingleObject", 0x2f0, wait_class(0), true));
            if let Some(l) = frames.present(t0 + Duration::from_millis(10 * k)) {
                line = Some(l);
            }
        }
        let line = line.expect("a line at the 60th present");
        println!("{line}");
        assert!(line.contains("present_thread:waitdetail:WaitForSingleObject:h0:infinite=2."), "{line}");
        assert!(line.contains("present_thread:waitdetail:WaitForSingleObject:h0:infinite#=2.00"), "{line}");
        assert!(line.contains("present_thread:waitdetail:WaitForSingleObject:h1:finite#=1.00"), "{line}");
        assert!(line.contains("present_thread:waitdetail:WaitForSingleObject:h1:zero#=1.00"), "{line}");
        assert!(line.contains("present_thread:waitdetail:Sleep:none:sleep2-4ms#=1.00"), "{line}");
        assert!(line.contains("present_thread:wait:WaitForSingleObject#=3.00"), "a poll is not a span: {line}");
        assert!(line.contains("present_thread:wait:Sleep#=1.00"), "{line}");
        assert!(line.contains("present_thread:polls#=1.00"), "{line}");
        assert!(line.contains("handle_value:h0=452.00"), "0x1c4 is 452: {line}");
        assert!(frames.waits.is_empty(), "the period starts over");
    }

    #[test]
    fn the_detail_table_is_bounded_and_the_rest_is_summed() {
        let mut w = PresenterWaits::default();
        for k in 1..=(MAX_WAIT_ENTRIES + 10) {
            w.record("kernel32 WaitForSingleObject", k, 1, 5);
        }
        assert_eq!(w.entries.len(), MAX_WAIT_ENTRIES);
        assert_eq!(w.other, (50, 10));
        assert_eq!(sleep_class(0), 3);
        assert_eq!(sleep_class(40), 8);
        assert_eq!(wait_class(u32::MAX), 2);
    }

    /// `cargo test -p tessera-shim --release --offline -- --ignored --nocapture ledger_cost`
    #[test]
    #[ignore = "a measurement, not a check"]
    fn ledger_cost() {
        const N: u32 = 10_000_000;
        let t = Instant::now();
        for _ in 0..N {
            let _s = scope(Cat::Recording);
            recorded(3);
        }
        println!("scope(Recording) + recorded: {:.1} ns a call (1 in {SAMPLE} reads the clock)", t.elapsed().as_nanos() as f64 / f64::from(N));
        let t = Instant::now();
        for _ in 0..N / 10 {
            let _s = scope(Cat::Execute);
        }
        println!("scope(Execute), always timed: {:.1} ns a call", t.elapsed().as_nanos() as f64 / f64::from(N / 10));
        let lock = Tracked::new(LockId::Answers, 0u32);
        let t = Instant::now();
        for _ in 0..N {
            *lock.lock() += 1;
        }
        println!("Tracked lock, free: {:.1} ns a call", t.elapsed().as_nanos() as f64 / f64::from(N));
    }

    #[test]
    fn spans_are_kept_by_name_per_thread() {
        let before = thread_totals();
        {
            let _a = span("a test span");
            std::thread::sleep(Duration::from_millis(3));
        }
        {
            let mut b = span("another test span");
            b.next("a test span");
        }
        let d = thread_totals().since(&before);
        let a = d.spans.iter().find(|s| s.0 == "a test span").unwrap();
        let other = d.spans.iter().find(|s| s.0 == "another test span").unwrap();
        assert_eq!((a.2, other.2), (2, 1));
        assert!(a.1 >= 2_000_000);
    }

    #[test]
    fn the_line_names_the_waits_sorted_and_says_what_is_unaccounted() {
        let _one = PRESENTER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut frames = Frames::new();
        let t0 = Instant::now();
        assert!(frames.present(t0).is_none());
        std::thread::spawn(|| {
            for _ in 0..PERIOD {
                let _pages = scope(Cat::PageMappings);
            }
        })
        .join()
        .unwrap();
        let mut line = None;
        for k in 1..=PERIOD {
            {
                let _w = scope(Cat::FrameWait).kind(2);
                std::thread::sleep(Duration::from_millis(4));
            }
            {
                let _e = scope(Cat::Execute);
                let _store = scope(Cat::Stores);
                let _query = scope(Cat::StoreQuery);
            }
            {
                let _t = span("kernel32 Sleep");
                std::thread::sleep(Duration::from_millis(1));
            }
            {
                let _m = span("the title's XMemMapPhysicalPages");
                std::thread::sleep(Duration::from_millis(2));
            }
            if let Some(l) = frames.present(t0 + Duration::from_millis(8 * k)) {
                line = Some(l);
            }
        }
        let line = line.expect("a line at the 60th present");
        println!("{line}");
        assert!(line.starts_with("tessera-shim: frame ledger: presents="));
        assert!(line.contains("frame 8.0 ms avg"), "{line}");
        assert!(line.contains("in WaitFrameEventX 4."), "{line}");
        assert!(line.contains("flip 4."), "{line}");
        assert!(line.contains("Sleep 1."), "{line}");
        assert!(line.contains("XMemMapPhysicalPages"), "{line}");
        assert!(line.contains("unaccounted"), "{line}");
        assert!(line.contains("present_thread:Execute#=1.00"), "{line}");
        assert!(line.contains("present_thread:bottom-of-pipe_stores#=1.00"), "{line}");
        assert!(line.contains("present_thread:guarded_store_VirtualQuery#=1.00"), "{line}");
        assert!(line.contains("present_thread:guarded_store_exchange#=0.00"), "{line}");
        assert!(line.contains("present_thread:CopyPageMappingsBatchX#=0.00"), "{line}");
        assert_eq!(frames.presents, 0, "the period starts over");
    }
}
