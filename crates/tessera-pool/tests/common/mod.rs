//! Helpers shared by the integration tests of the pool. Not every test file uses every helper.
#![allow(dead_code)]

use std::sync::Arc;
use tessera_pool::*;

pub const MIB: u64 = 1 << 20;
pub const PAGE_U: usize = PAGE_SIZE as usize;

pub fn gpu_or_skip(test: &str) -> Option<Arc<Gpu>> {
    match Gpu::new() {
        Ok(g) if g.sparse => {
            eprintln!("{test}: device {}", g.device_name);
            Some(g)
        }
        Ok(g) => {
            eprintln!("SKIP {test}: {} cannot bind sparse memory", g.device_name);
            None
        }
        Err(e) => {
            eprintln!("SKIP {test}: {e}");
            None
        }
    }
}

pub fn pool_or_skip(test: &str, gpu: &Arc<Gpu>, cfg: PoolConfig) -> Option<Pool> {
    match Pool::with_gpu(gpu.clone(), &cfg) {
        Ok(p) => Some(p),
        Err(e @ (PoolError::NoMemoryType(_) | PoolError::TooLarge { .. } | PoolError::NoSparse)) => {
            eprintln!("SKIP {test}: {e}");
            None
        }
        Err(e) => panic!("{test}: pool creation failed: {e}"),
    }
}

pub fn shuffle<T>(v: &mut [T], seed: u64) {
    let mut s = seed;
    for i in (1..v.len()).rev() {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        v.swap(i, ((s >> 33) as usize) % (i + 1));
    }
}

/// A 64-bit pattern for word `w` of slot `slot`.
pub fn pattern(slot: usize, w: usize) -> u64 {
    let x = ((slot as u64) << 20 | w as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^ (x >> 29)
}

/// Address space reserved for a test and given back when dropped. Declare it before the pool.
pub struct Area {
    pub ptr: *mut u8,
    pub len: usize,
}

impl Area {
    pub fn new(pages: usize) -> Area {
        let len = pages * PAGE_U;
        Area { ptr: reserve(len).expect("reserve"), len }
    }
    pub fn slot(&self, i: usize) -> *mut u8 {
        assert!((i + 1) * PAGE_U <= self.len);
        // SAFETY: inside the reservation.
        unsafe { self.ptr.add(i * PAGE_U) }
    }
    pub fn addr(&self, i: usize) -> u64 {
        self.slot(i) as u64
    }
    // The test owns the mapping and touches it from one thread, so a second reference cannot be live.
    #[allow(clippy::mut_from_ref)]
    pub fn words(&self, slot: usize) -> &mut [u64] {
        // SAFETY: the slot is mapped read-write by the test before this is called.
        unsafe { std::slice::from_raw_parts_mut(self.slot(slot).cast::<u64>(), PAGE_U / 8) }
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        // SAFETY: the range came from `reserve`; the pool that mapped into it is dropped first (tests
        // declare the area before the pool).
        unsafe { release(self.ptr, self.len).unwrap() };
    }
}

/// Allocates `pages` pages of `class` as runs of at most `run` pages and returns every page.
pub fn alloc_all(pool: &Pool, class: PageClass, pages: u32, run: u32) -> Vec<PageIndex> {
    let mut out = Vec::new();
    let mut left = pages;
    while left > 0 {
        let n = left.min(run);
        let r = pool.alloc_pages(class, n).unwrap();
        out.extend(r.pages());
        left -= n;
    }
    out
}

/// The bytes as little-endian 64-bit words.
pub fn le_words(bytes: &[u8]) -> Vec<u64> {
    bytes.as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect()
}

/// Median of three runs, for printing.
pub fn three(v: [f64; 3]) -> String {
    format!("{:.2} / {:.2} / {:.2}", v[0], v[1], v[2])
}
