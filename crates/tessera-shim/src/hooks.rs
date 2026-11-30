//! Hooks the host program (VIctory's console API crate) hands to the shim before the title creates
//! its device. They mirror `victory_gpu::resource::use_allocator`, `use_page_mapper`,
//! `use_many_page_mapper`, `victory_gpu::on_failure` and the console model.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use crate::log::set_logger;

/// `(size, allocation attributes)` to memory of the title's allocator, null on failure.
pub type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
/// `(memory, the attributes it was allocated with)`.
pub type FreeRoutine = extern "system" fn(*mut c_void, u64);
/// Maps the physical pages behind one range of title memory at another, `(to, from, len)`; `from`
/// 0 unmaps. False on failure.
pub type PageMapper = fn(u64, u64, u64) -> bool;
/// As [`PageMapper`], many at once, in order.
pub type ManyPageMapper = fn(&[(u64, u64, u64)]) -> bool;
/// A host failure the shim cannot go on after; the host ends the process.
pub type FailureReporter = fn(&str) -> !;

static ALLOCATOR: OnceLock<(AllocRoutine, FreeRoutine)> = OnceLock::new();
static PAGE_MAPPER: OnceLock<PageMapper> = OnceLock::new();
static MANY_PAGE_MAPPER: OnceLock<ManyPageMapper> = OnceLock::new();
static FAILURE: OnceLock<FailureReporter> = OnceLock::new();
static VIDEO_MEMORY: AtomicUsize = AtomicUsize::new(10 << 30);
static SYSTEM_MEMORY: AtomicUsize = AtomicUsize::new(7 << 29);

/// Committed resources take their memory from the title's general allocator, as on the console,
/// where titles hook it to place graphics memory themselves. Set before the device exists; the
/// first call wins.
pub fn use_allocator(alloc: AllocRoutine, free: FreeRoutine) {
    let _ = ALLOCATOR.set((alloc, free));
}

/// The host's page mapper, for the queues' page-mapping copies. The first call wins.
pub fn use_page_mapper(mapper: PageMapper) {
    let _ = PAGE_MAPPER.set(mapper);
}

/// The host's mapper of many pages at once; preferred over [`use_page_mapper`] when both are set.
pub fn use_many_page_mapper(mapper: ManyPageMapper) {
    let _ = MANY_PAGE_MAPPER.set(mapper);
}

/// Names the function that ends the run on a host failure. Stored; the shim has no host GPU to fail
/// yet, so nothing calls it today.
pub fn on_failure(report: FailureReporter) {
    let _ = FAILURE.set(report);
}

/// The memory sizes the DXGI adapter reports: dedicated video and shared system, in bytes. The
/// default is a Series X (10 GiB and 3.5 GiB).
pub fn set_title_memory(video: usize, system: usize) {
    VIDEO_MEMORY.store(video, Ordering::Relaxed);
    SYSTEM_MEMORY.store(system, Ordering::Relaxed);
}

pub(crate) fn allocator() -> Option<(AllocRoutine, FreeRoutine)> {
    ALLOCATOR.get().copied()
}

pub(crate) fn page_mapper() -> Option<PageMapper> {
    PAGE_MAPPER.get().copied()
}

pub(crate) fn many_page_mapper() -> Option<ManyPageMapper> {
    MANY_PAGE_MAPPER.get().copied()
}

pub(crate) fn title_memory() -> (usize, usize) {
    (
        VIDEO_MEMORY.load(Ordering::Relaxed),
        SYSTEM_MEMORY.load(Ordering::Relaxed),
    )
}

/// Reports a host failure through the host's reporter, or panics when there is none.
#[allow(dead_code)]
pub(crate) fn fail(what: &str) -> ! {
    match FAILURE.get() {
        Some(report) => report(what),
        None => panic!("tessera-shim: {what}"),
    }
}

/// Ends the native renderer in an orderly way (see [`crate::unix::shutdown_native`]). The host calls it before the process
/// ends (`victory_gpu::pipeline::save_pipeline_cache` in the facade, which the HLE calls from its `end`, and the facade's
/// `atexit` handler).
pub fn shutdown_native() {
    crate::unix::shutdown_native();
}

/// The host changed, or is about to change, title memory `[at, at + len)`: freed, decommitted, unmapped, split, replaced or
/// committed again. A length of 0 is the release of the whole reservation at `at`. Drops the guarded store's cached
/// destinations there (`bop_cache.rs`); does nothing unless that cache is on.
pub fn title_memory_changed(at: usize, len: usize) {
    crate::bop_cache::title_memory_changed(at, len);
}

/// The timer of one title-memory notice handled by the facade's pool bridge (`TESSERA_POOL_XMEM=1`): the ledger's
/// "pool bridge" category, summed over threads and read for the presenting thread. Drop it when the notice is done.
#[must_use]
pub struct BridgeTimer(#[allow(dead_code)] crate::ledger::Scope);

/// Starts a [`BridgeTimer`].
pub fn bridge_timer() -> BridgeTimer {
    BridgeTimer(crate::ledger::scope(crate::ledger::Cat::PoolBridge))
}

/// Text for the periodic presents line: `key=value` pairs, each led by a space, or empty.
pub type StatusText = fn() -> String;

static POOL_STATUS: OnceLock<StatusText> = OnceLock::new();

/// The pool bridge's counters for the periodic presents line (`diag::presented`). The first call wins. Without a call (the
/// bridge is off) the line is the one older builds wrote.
pub fn set_pool_status(text: StatusText) {
    let _ = POOL_STATUS.set(text);
}

pub(crate) fn pool_status() -> String {
    POOL_STATUS.get().map(|f| f()).unwrap_or_default()
}
