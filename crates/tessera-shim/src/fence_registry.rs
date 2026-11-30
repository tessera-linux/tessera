//! Which fence, if any, owns an address. A fence's value lives at the address `GetCompletionAddress` hands out, and the title can
//! make a command list store there at the bottom of the pipe; the store path asks this registry whether an address is one.
//!
//! The entries are `(address of the 8-byte value, fence object pointer)`, sorted by address, behind a read-write lock. A store
//! costs one relaxed load when no fence exists and a binary search under a read lock otherwise; nothing is allocated. A fence
//! removes itself before it is freed, and that takes the write lock, so a fence found by [`with_fence`] stays alive until the
//! closure returns.

use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static ENTRIES: RwLock<Vec<(u64, usize)>> = RwLock::new(Vec::new());
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// Adds a fence whose value is at `address`.
pub(crate) fn insert(address: u64, fence: usize) {
    let mut entries = ENTRIES.write().unwrap_or_else(|e| e.into_inner());
    let at = entries.partition_point(|e| e.0 < address);
    entries.insert(at, (address, fence));
    COUNT.store(entries.len(), Ordering::Release);
}

/// Removes the fence whose value is at `address`.
pub(crate) fn remove(address: u64) {
    let mut entries = ENTRIES.write().unwrap_or_else(|e| e.into_inner());
    if let Ok(at) = entries.binary_search_by_key(&address, |e| e.0) {
        entries.remove(at);
    }
    COUNT.store(entries.len(), Ordering::Release);
}

/// Calls `f` with the fence pointer and the value address of each fence whose 8 value bytes overlap the `bytes` at `address`.
/// Returns how many fences it called `f` for (0 or 1 in practice: fence values do not overlap).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn with_fence(address: u64, bytes: usize, mut f: impl FnMut(usize, u64)) -> usize {
    if COUNT.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let end = address.saturating_add(bytes as u64);
    let entries = ENTRIES.read().unwrap_or_else(|e| e.into_inner());
    // The first entry that starts at or after `address`, and the one before it (which may start before and cover it).
    let next = entries.partition_point(|e| e.0 < address);
    let mut found = 0;
    for &(value_address, fence) in entries[next.saturating_sub(1)..].iter() {
        if value_address >= end {
            break;
        }
        if value_address + 8 > address {
            f(fence, value_address);
            found += 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_inside_a_value_finds_its_fence_and_others_find_none() {
        // Addresses far from any real fence of other tests.
        let (a, b) = (0x7fff_0000_1000u64, 0x7fff_0000_2000u64);
        insert(b, 2);
        insert(a, 1);
        let find = |address, bytes| {
            let mut hit = Vec::new();
            with_fence(address, bytes, |f, v| hit.push((f, v)));
            hit
        };
        assert_eq!(find(a, 8), [(1, a)]);
        assert_eq!(find(a, 4), [(1, a)]);
        assert_eq!(find(a + 4, 4), [(1, a)], "the high half");
        assert_eq!(find(a + 7, 1), [(1, a)]);
        assert_eq!(find(a + 8, 4), []);
        assert_eq!(find(a - 4, 4), []);
        assert_eq!(find(a - 4, 8), [(1, a)], "a store that straddles the start");
        assert_eq!(find(b, 8), [(2, b)]);
        remove(a);
        assert_eq!(find(a, 8), []);
        assert_eq!(find(b, 4), [(2, b)]);
        remove(b);
        assert_eq!(find(b, 4), []);
    }
}
