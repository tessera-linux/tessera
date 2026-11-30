//! Windows stores for the queue's immediate and deferred completions.

use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;

use crate::diag;

#[cfg(all(target_arch = "x86_64", target_env = "msvc"))]
use crate::ledger::{Cat, scope};

#[cfg(all(target_arch = "x86_64", target_env = "msvc"))]
unsafe extern "C" {
    fn tessera_store_is_writable_data(address: *mut c_void, width: usize) -> i32;
    fn tessera_store_writable_region(address: *mut c_void, width: usize, lo: *mut usize, hi: *mut usize) -> i32;
    fn tessera_guarded_exchange(address: *mut c_void, value: u64, width: usize) -> i32;
}

#[cfg(all(target_arch = "x86_64", target_env = "msvc"))]
pub(crate) fn guarded_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TESSERA_SHIM_GUARDED_BOP_WRITES").is_some_and(|v| v == "1"))
}

#[cfg(all(target_arch = "x86_64", target_env = "msvc"))]
fn try_guarded(address: *mut c_void, value: u64, width: usize) -> bool {
    try_guarded_with(address, value, width, crate::bop_cache::enabled())
}

/// The guarded exchange, contained. False means it did not happen and the caller falls back.
#[cfg(all(target_arch = "x86_64", target_env = "msvc"))]
fn exchange(address: *mut c_void, value: u64, width: usize) -> bool {
    let _timed = scope(Cat::StoreExchange);
    // SAFETY: the range and alignment were checked. The exchange catches faults if protection
    // changed since the check, or since the cache entry was made.
    unsafe { tessera_guarded_exchange(address, value, width) != 0 }
}

/// A destination found in the cache skips the `VirtualQuery`. A fault through such an entry drops it and
/// returns false, so the store goes to `WriteProcessMemory`, as a store after a failed query does.
#[cfg(all(target_arch = "x86_64", target_env = "msvc"))]
fn try_cached(address: *mut c_void, value: u64, width: usize) -> bool {
    let at = address as u64;
    if crate::bop_cache::lookup(at, width) {
        diag::BOP_CACHE_HITS.fetch_add(1, Relaxed);
        if exchange(address, value, width) {
            return true;
        }
        crate::bop_cache::drop_address(at);
        return false;
    }
    diag::BOP_CACHE_MISSES.fetch_add(1, Relaxed);
    let token = crate::bop_cache::begin(at);
    let (mut lo, mut hi) = (0usize, 0usize);
    let found = {
        let _timed = scope(Cat::StoreQuery);
        // SAFETY: VirtualQuery checks the range without dereferencing the address.
        unsafe { tessera_store_writable_region(address, width, &mut lo, &mut hi) != 0 }
    };
    if !found {
        crate::bop_cache::cancel(token);
        return false;
    }
    diag::note_region((hi - lo) as u64);
    let worked = exchange(address, value, width);
    crate::bop_cache::finish(token, at, (lo as u64, hi as u64), worked);
    worked
}

#[cfg(all(target_arch = "x86_64", target_env = "msvc"))]
fn try_guarded_with(address: *mut c_void, value: u64, width: usize, cached: bool) -> bool {
    if address.is_null() || !matches!(width, 4 | 8) || address as usize % width != 0 {
        return false;
    }
    if cached {
        return try_cached(address, value, width);
    }
    let writable = {
        let _timed = scope(Cat::StoreQuery);
        // SAFETY: VirtualQuery checks the range without dereferencing the address.
        unsafe { tessera_store_is_writable_data(address, width) != 0 }
    };
    if !writable {
        return false;
    }
    let _timed = scope(Cat::StoreExchange);
    // SAFETY: the range and alignment were checked. The exchange catches faults if protection
    // changes before the store.
    unsafe { tessera_guarded_exchange(address, value, width) != 0 }
}

pub(crate) fn write(address: u64, value: u64, width: usize) -> bool {
    if !matches!(width, 4 | 8) {
        return false;
    }
    #[cfg(all(target_arch = "x86_64", target_env = "msvc"))]
    if guarded_enabled() && try_guarded(address as *mut c_void, value, width) {
        diag::GUARDED_STORES.fetch_add(1, Relaxed);
        return true;
    }

    diag::WPM_STORES.fetch_add(1, Relaxed);
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WriteProcessMemory(
            process: *mut c_void,
            address: *mut c_void,
            buffer: *const c_void,
            size: usize,
            written: *mut usize,
        ) -> i32;
    }
    let bytes = value.to_le_bytes();
    // SAFETY: the queue supplies a width of 4 or 8; Windows validates the title's destination.
    unsafe {
        WriteProcessMemory(
            usize::MAX as *mut c_void,
            address as *mut c_void,
            bytes.as_ptr().cast(),
            width,
            std::ptr::null_mut(),
        ) != 0
    }
}

#[cfg(all(test, target_arch = "x86_64", target_env = "msvc"))]
mod tests {
    use super::*;
    use std::ptr::null_mut;

    const PAGE: usize = 4096;
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_DECOMMIT: u32 = 0x4000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READONLY: u32 = 2;
    const PAGE_READWRITE: u32 = 4;
    const PAGE_EXECUTE_READWRITE: u32 = 0x40;
    const PAGE_GUARD: u32 = 0x100;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protection: u32) -> *mut c_void;
        fn VirtualProtect(address: *mut c_void, size: usize, protection: u32, old: *mut u32) -> i32;
        fn VirtualFree(address: *mut c_void, size: usize, kind: u32) -> i32;
    }

    struct Allocation(*mut c_void);

    impl Drop for Allocation {
        fn drop(&mut self) {
            // SAFETY: this is the reservation base returned by VirtualAlloc.
            unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn windows_bottom_of_pipe_guard_contains_real_faults() {
        // SAFETY: the test owns the allocation and changes its protection on this thread.
        unsafe {
            let page = VirtualAlloc(null_mut(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
            assert!(!page.is_null());
            let _allocation = Allocation(page);
            assert!(try_guarded(page, 0x0123_4567_89ab_cdef, 8));
            assert!(try_guarded(page, 0xfedc_ba98, 4));
            assert_eq!(page.cast::<u64>().read_volatile(), 0x0123_4567_fedc_ba98);
            assert!(!try_guarded(page.byte_add(1), 7, 4));
            assert!(!try_guarded(page.byte_add(PAGE - 4), 7, 8));

            let mut old = 0;
            for protect in [PAGE_EXECUTE_READWRITE, PAGE_READWRITE | PAGE_GUARD, PAGE_READONLY] {
                assert_ne!(VirtualProtect(page, PAGE, protect, &mut old), 0);
                // The query decides each time here: no entry from the earlier steps stands for this page.
                crate::bop_cache::clear();
                assert!(!try_guarded(page, 7, 8));
            }
            // Bypass the query as if the destination changed protection after it.
            assert_eq!(tessera_guarded_exchange(page, 7, 8), 0);
            assert_eq!(page.cast::<u64>().read_volatile(), 0x0123_4567_fedc_ba98);
            assert_ne!(VirtualFree(page, PAGE, MEM_DECOMMIT), 0);
            assert!(!try_guarded(page, 7, 4));
            assert_eq!(tessera_guarded_exchange(page, 7, 4), 0);
            assert_eq!(VirtualAlloc(page, PAGE, MEM_COMMIT, PAGE_READWRITE), page);
            assert!(try_guarded(page, 7, 4));
            assert_eq!(page.cast::<u32>().read_volatile(), 7);
        }
    }

    fn counters() -> (u64, u64, u64) {
        (
            diag::BOP_CACHE_HITS.load(Relaxed),
            diag::BOP_CACHE_MISSES.load(Relaxed),
            diag::BOP_CACHE_INVALIDATIONS.load(Relaxed),
        )
    }

    /// A destination in the cache whose page then changes without any notice must not take the store through the
    /// stale entry: the fault is contained, the entry drops, and the fallback is the only way in.
    #[test]
    fn windows_bottom_of_pipe_cache_survives_unannounced_changes() {
        crate::bop_cache::clear();
        // SAFETY: the test owns the allocations and changes their protection on this thread.
        unsafe {
            let page = VirtualAlloc(null_mut(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
            assert!(!page.is_null());
            let _allocation = Allocation(page);
            let word = page.cast::<u64>();
            let value = || word.read_volatile();

            let (h0, m0, i0) = counters();
            assert!(try_guarded_with(page, 1, 8, true));
            assert!(try_guarded_with(page, 2, 8, true));
            assert!(try_guarded_with(page.byte_add(8), 3, 8, true));
            let (h1, m1, _) = counters();
            assert_eq!((h1 - h0, m1 - m0), (2, 1), "one query, then hits in the same slot");
            assert_eq!(value(), 2);

            // Read-only: the entry is stale. The store faults, is contained, and nothing changes.
            let mut old = 0;
            assert_ne!(VirtualProtect(page, 2 * PAGE, PAGE_READONLY, &mut old), 0);
            assert!(!try_guarded_with(page, 9, 8, true));
            assert_eq!(value(), 2);
            let (_, _, i1) = counters();
            assert_eq!(i1 - i0, 1, "the fault dropped the entry");
            // The entry is gone: the next store queries again and the query refuses it.
            let (_, m2, _) = counters();
            assert!(!try_guarded_with(page, 9, 8, true));
            assert_eq!(counters().1 - m2, 1);
            assert_ne!(VirtualProtect(page, 2 * PAGE, PAGE_READWRITE, &mut old), 0);
            assert!(try_guarded_with(page, 4, 8, true));
            assert!(try_guarded_with(page, 5, 8, true));
            assert_eq!(value(), 5);

            // Guard page set behind the entry: the guard exception is contained too.
            assert_ne!(VirtualProtect(page, PAGE, PAGE_READWRITE | PAGE_GUARD, &mut old), 0);
            // Either the store is refused and nothing changes, or the host lets it through; what it
            // must not do is raise the exception into the caller or report a different outcome than happened.
            let through = try_guarded_with(page, 6, 8, true);
            eprintln!("guard page behind a cache entry: store {}", if through { "went through" } else { "contained" });
            assert_eq!(value(), if through { 6 } else { 5 });
            assert_ne!(VirtualProtect(page, PAGE, PAGE_READWRITE, &mut old), 0);
            assert!(try_guarded_with(page, 7, 8, true));
            assert!(try_guarded_with(page, 8, 8, true));
            assert_eq!(value(), 8);

            // Decommit behind the entry.
            assert_ne!(VirtualFree(page, PAGE, MEM_DECOMMIT), 0);
            assert!(!try_guarded_with(page, 10, 8, true));
            assert_eq!(VirtualAlloc(page, PAGE, MEM_COMMIT, PAGE_READWRITE), page);
            assert!(try_guarded_with(page, 11, 8, true));
            assert!(try_guarded_with(page, 12, 8, true));
            assert_eq!(value(), 12);
        }
    }

    #[test]
    fn windows_bottom_of_pipe_cache_survives_free_and_reallocation() {
        crate::bop_cache::clear();
        // SAFETY: the test owns the allocation; it is released and taken again at the same address.
        unsafe {
            let page = VirtualAlloc(null_mut(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
            assert!(!page.is_null());
            assert!(try_guarded_with(page, 1, 4, true));
            assert!(try_guarded_with(page, 2, 4, true));
            // Freed with no notice: the entry is stale and the store must not land anywhere.
            assert_ne!(VirtualFree(page, 0, MEM_RELEASE), 0);
            let (_, _, i0) = counters();
            assert!(!try_guarded_with(page, 3, 4, true));
            assert_eq!(counters().2 - i0, 1);
            // The same address taken again, this time read-only: refused.
            let again = VirtualAlloc(page, PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READONLY);
            if again == page {
                assert!(!try_guarded_with(page, 4, 4, true));
                assert_eq!(page.cast::<u32>().read_volatile(), 0);
                let mut old = 0;
                assert_ne!(VirtualProtect(page, PAGE, PAGE_READWRITE, &mut old), 0);
                assert!(try_guarded_with(page, 5, 4, true));
                assert_eq!(page.cast::<u32>().read_volatile(), 5);
                // The same, with a notice instead of a fault: the entry goes without a failed store.
                let (_, m0, i1) = counters();
                crate::bop_cache::title_memory_changed(page as usize, PAGE);
                if crate::bop_cache::enabled() {
                    assert_eq!(counters().2 - i1, 1);
                    assert!(try_guarded_with(page, 6, 4, true));
                    assert_eq!(counters().1 - m0, 1, "a query is made again after a notice");
                }
                assert_ne!(VirtualFree(page, 0, MEM_RELEASE), 0);
            }
        }
    }

    /// Through `write`, as the queue calls it: with the switches the process was started with, a
    /// store to memory that turned read-only fails (through the fallback) and later ones succeed in order.
    #[test]
    fn windows_bottom_of_pipe_write_keeps_order_and_fallback_after_change() {
        // SAFETY: the test owns the allocation and changes its protection on this thread.
        unsafe {
            let page = VirtualAlloc(null_mut(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
            assert!(!page.is_null());
            let _allocation = Allocation(page);
            let words = page.cast::<u64>();
            for (i, v) in [10u64, 11, 12].into_iter().enumerate() {
                assert!(write(words.add(i) as u64, v, 8));
            }
            assert!(write(words as u64, 13, 8));
            let mut old = 0;
            assert_ne!(VirtualProtect(page, PAGE, PAGE_READONLY, &mut old), 0);
            let wpm_before = diag::WPM_STORES.load(Relaxed);
            assert!(!write(words as u64, 14, 8));
            assert_eq!(diag::WPM_STORES.load(Relaxed) - wpm_before, 1, "the failed store went through the fallback");
            assert_ne!(VirtualProtect(page, PAGE, PAGE_READWRITE, &mut old), 0);
            assert!(write(words as u64, 15, 8));
            assert_eq!([words.read(), words.add(1).read(), words.add(2).read()], [15, 11, 12]);
        }
    }
}
