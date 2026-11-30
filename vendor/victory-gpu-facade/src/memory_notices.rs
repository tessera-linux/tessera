//! The notices VIctory's runtime gave its GPU layer about title memory.
//!
//! VIctory's GPU layer worked on host copies of title memory (shadow, watch, in-place heaps,
//! `titlewrite`). To keep them right it made pages of title memory read-only ("guards") and learned
//! of changes from these calls. In this build nothing copies title memory and nothing is guarded,
//! so none of the calls has an effect to report. None returns a value the runtime reads: the
//! functions return nothing, or a guard that the caller keeps alive and drops. The decision for each
//! is written beside it. Why this is safe for a boot with the null renderer:
//!
//! - A guarded page made a kernel write (`ReadFile`, `fread`, DirectStorage) fail with a short read
//!   instead of faulting into VIctory's handler; `kernel_writing` opened the blocks first. With no
//!   guards, no page is read-only for that reason, so a plain pass-through read works.
//! - `title_memory_remapping` and `title_memory_reading` were the two sides of a lock between a
//!   thread that changes mappings and a thread that reads title memory in place for the GPU copy.
//!   There is no such reader. (The one reader left is a test in xmem.rs.)
//!
//! `// shortcut:` once a pool or a GPU reads title memory (step 6 of docs/research/15), the guards'
//! work comes back in a different form and these become the pool's notices.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::pool_bridge as pool;

/// The highest end (`at + len`) of any range of title memory the runtime has reserved, mapped or shown so far. The native
/// backend's title range is derived from it (`tessera_shim::unix::title_range`).
static HIGH_WATER: AtomicU64 = AtomicU64::new(0);

fn note_end(at: usize, len: usize) {
    HIGH_WATER.fetch_max((at as u64).saturating_add(len as u64), Ordering::Relaxed);
}

/// The highest end of the title memory seen so far, 0 if none.
pub fn title_memory_high_water() -> u64 {
    HIGH_WATER.load(Ordering::Relaxed)
}

/// A kernel write into title memory is under way until this is dropped.
///
/// VIctory: opened the guarded blocks under the range, kept the refresh from guarding them again
/// until the drop, and forgot what it knew of them (`watch.rs:3942`). Here: nothing is guarded.
pub struct KernelWrite;

/// Before our own write into title memory `[at, at + len)` through the kernel.
///
/// VIctory: opened guarded blocks, then told the descriptor layer the range changed
/// (`watch.rs:3915`). Here: nothing.
pub fn kernel_will_write(at: usize, len: usize) {
    if pool::enabled() {
        pool::n_kernel_write(at, len, None);
    }
}

/// See [`KernelWrite`]. VIctory's version returned a guard whose drop un-registered the range.
pub fn kernel_writing(_at: usize, _len: usize) -> KernelWrite {
    KernelWrite
}

/// The bytes of a write the guards do not see are there (`watch.rs:4021`). Here: nothing.
pub fn title_memory_written(at: usize, len: usize, pages: bool) {
    if pool::enabled() {
        pool::n_kernel_write(at, len, Some(pages));
    }
}

/// A reservation `[at, at + len)` came to exist (`watch.rs:2500`: the range became known to the
/// shadow). Here: nothing.
pub fn title_memory_allocated(at: usize, len: usize) {
    note_end(at, len);
    // A commit over memory that is there can change its protection.
    tessera_shim::hooks::title_memory_changed(at, len);
    if pool::enabled() {
        pool::n_allocated(at, len);
    }
}

/// A reservation was released (`watch.rs:4361`: the range's host copies were dropped). Nothing.
/// The shim's guarded-store cache drops what it knows of the range (`len` 0 is the whole reservation).
pub fn title_memory_freed(at: usize, len: usize) {
    tessera_shim::hooks::title_memory_changed(at, len);
    if pool::enabled() {
        pool::n_freed(at, len);
    }
}

/// A range became a placeholder (`watch.rs:2435`). Nothing.
pub fn title_memory_placeholder(at: usize, len: usize) {
    note_end(at, len);
    tessera_shim::hooks::title_memory_changed(at, len);
    if pool::enabled() {
        pool::n_placeholder(at, len);
    }
}

/// A placeholder is about to be replaced by a view (`watch.rs:2442`). Nothing.
pub fn title_memory_replacing_placeholder(at: usize, len: usize) {
    tessera_shim::hooks::title_memory_changed(at, len);
    // Not a commit: the HLE's `show` calls this before every view too (xmem.rs:1746). A commit over a placeholder reaches the
    // bridge through `title_memory_allocated` (xmem.rs:172).
    if pool::enabled() {
        pool::n_counted();
    }
}

/// The runtime mapped title memory (`watch.rs:4317`: made it unguarded and writable). Nothing.
pub fn title_memory_remapped(at: usize, len: usize) {
    note_end(at, len);
    if pool::enabled() {
        pool::n_counted();
    }
}

/// The runtime is about to unmap title memory (`watch.rs:4327`). Nothing.
pub fn title_memory_unmapping(at: usize, len: usize) {
    tessera_shim::hooks::title_memory_changed(at, len);
    if pool::enabled() {
        pool::n_unmapping(at, len);
    }
}

/// A placeholder is about to be split (`watch.rs:4083`). Nothing.
pub fn title_memory_splitting(at: usize, len: usize) {
    tessera_shim::hooks::title_memory_changed(at, len);
    // The unmapping of the whole view follows (xmem.rs:1875-1877); the overlay is forgotten there.
    if pool::enabled() {
        pool::n_counted();
    }
}

/// A view the runtime made of a section is shown at `[at, at + len)` (`watch.rs:1954`). Nothing.
pub fn title_view_shown(at: usize, len: usize) {
    note_end(at, len);
    if pool::enabled() {
        pool::n_counted();
    }
}

/// A section (a pagefile mapping handle) of `bytes` came to exist (`inplace.rs:313`). Nothing.
pub fn title_memory_section(section: usize, bytes: u64, _committed: bool) {
    if pool::enabled() {
        pool::n_section(section, bytes);
    }
}

/// A section was closed (`inplace.rs:324`). Nothing.
pub fn title_memory_section_gone(section: usize) {
    if pool::enabled() {
        pool::n_section_gone(section);
    }
}

/// A view of `section` at `offset` is shown at `[at, at + len)` (`inplace.rs:340`). Nothing.
pub fn title_memory_view(at: usize, len: usize, section: usize, offset: u64) {
    note_end(at, len);
    if pool::enabled() {
        pool::n_view(at, len, section, offset);
    }
}

/// A mapping change is under way until this is dropped. VIctory: the write half of a lock
/// (`watch.rs:4268`) that waited for in-place readers. Here: no readers, so no lock.
pub struct Remapping {
    /// The pool bridge held this thread's views back; they go in one batch when the guard drops.
    queued: bool,
}

pub fn title_memory_remapping() -> Remapping {
    let queued = pool::enabled();
    if queued {
        pool::begin_change();
    }
    Remapping { queued }
}

impl Drop for Remapping {
    fn drop(&mut self) {
        if self.queued {
            pool::end_change();
        }
    }
}

/// A read of title memory in place until this is dropped. VIctory: the read half of that lock.
pub struct Reading;

pub fn title_memory_reading() -> Reading {
    Reading
}
