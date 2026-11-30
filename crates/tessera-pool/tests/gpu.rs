//! Tests that need a GPU. When Vulkan is not usable they print why and pass without testing.

use std::sync::Arc;
use tessera_pool::*;

const MIB: u64 = 1 << 20;
const PAGE_U: usize = PAGE_SIZE as usize;

fn gpu_or_skip(test: &str) -> Option<Arc<Gpu>> {
    match Gpu::new() {
        Ok(g) => {
            eprintln!("{test}: device {}", g.device_name);
            Some(g)
        }
        Err(e) => {
            eprintln!("SKIP {test}: {e}");
            None
        }
    }
}

fn pool_or_skip(test: &str, gpu: &Arc<Gpu>, cfg: PoolConfig) -> Option<Pool> {
    match Pool::with_gpu(gpu.clone(), &cfg) {
        Ok(p) => Some(p),
        Err(e @ (PoolError::NoMemoryType(_) | PoolError::TooLarge { .. })) => {
            eprintln!("SKIP {test}: {e}");
            None
        }
        Err(e) => panic!("{test}: pool creation failed: {e}"),
    }
}

fn shuffled(n: u32, seed: u64) -> Vec<PageIndex> {
    let mut v: Vec<u32> = (0..n).collect();
    let mut s = seed;
    for i in (1..v.len()).rev() {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        v.swap(i, ((s >> 33) as usize) % (i + 1));
    }
    v.into_iter().map(PageIndex).collect()
}

/// A 64-bit pattern for word `w` of slot `slot`.
fn pattern(slot: usize, w: usize) -> u64 {
    let x = ((slot as u64) << 20 | w as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^ (x >> 29)
}

struct Area {
    ptr: *mut u8,
    len: usize,
}
impl Area {
    fn new(pages: usize) -> Area {
        let len = pages * PAGE_U;
        Area { ptr: reserve(len).expect("reserve"), len }
    }
    fn slot(&self, i: usize) -> *mut u8 {
        assert!((i + 1) * PAGE_U <= self.len);
        // SAFETY: inside the reservation.
        unsafe { self.ptr.add(i * PAGE_U) }
    }
    // The test owns the mapping and touches it from one thread, so a second reference cannot be live.
    #[allow(clippy::mut_from_ref)]
    fn words(&self, slot: usize) -> &mut [u64] {
        // SAFETY: the slot is mapped read-write by the test before this is called.
        unsafe { std::slice::from_raw_parts_mut(self.slot(slot).cast::<u64>(), PAGE_U / 8) }
    }
}
impl Drop for Area {
    fn drop(&mut self) {
        // SAFETY: the range came from `reserve` and the pool that mapped into it is dropped first (the
        // tests declare the area before the pool).
        unsafe { release(self.ptr, self.len).unwrap() };
    }
}

/// Maps all of `run` in shuffled order at slots 0..n, plus an alias of `order[0]` at slot n.
/// Returns the shuffled order.
fn map_shuffled_with_alias(pool: &Pool, area: &Area, run: PageRun, seed: u64) -> Vec<PageIndex> {
    let n = run.count as usize;
    let order: Vec<PageIndex> = shuffled(run.count, seed).into_iter().map(|p| PageIndex(run.first.0 + p.0)).collect();
    // SAFETY: the area is reserved by this test and used by nothing else.
    unsafe {
        pool.map_pages(run.class, &order, area.slot(0)).unwrap();
        pool.map_pages(run.class, &order[..1], area.slot(n)).unwrap();
    }
    order
}

#[test]
fn shuffled_pages_and_alias_are_coherent_on_the_cpu() {
    let Some(gpu) = gpu_or_skip("coherence") else { return };
    for class in PageClass::ALL {
        let cfg = match class {
            PageClass::S => PoolConfig { s_bytes: 64 * MIB, v_bytes: 0, ..Default::default() },
            PageClass::V => PoolConfig { s_bytes: 0, v_bytes: 64 * MIB, ..Default::default() },
        };
        let area = Area::new(1024 + 1);
        let area2 = Area::new(1024);
        let Some(pool) = pool_or_skip("coherence", &gpu, cfg) else { continue };
        let run = pool.alloc_pages(class, 1024).unwrap();
        let order = map_shuffled_with_alias(&pool, &area, run, 1);
        // The same pages in pool order at a second place.
        // SAFETY: area2 is reserved by this test.
        unsafe { pool.map_run(run, area2.slot(0)).unwrap() };
        // Write one word per page through the shuffled mapping.
        for slot in 0..1024 {
            area.words(slot)[0] = pattern(slot, 0);
            area.words(slot)[PAGE_U / 8 - 1] = pattern(slot, 1);
        }
        // class V is slow to read, so read only the first words of some pages there.
        let check_slots: Vec<usize> = if class == PageClass::V { (0..1024).step_by(37).collect() } else { (0..1024).collect() };
        for &slot in &check_slots {
            let p = (order[slot].0 - run.first.0) as usize;
            assert_eq!(area2.words(p)[0], pattern(slot, 0), "{class:?} slot {slot}: pool-order mapping");
            assert_eq!(area2.words(p)[PAGE_U / 8 - 1], pattern(slot, 1));
        }
        // The alias at slot 1024 shows the page of slot 0.
        assert_eq!(area.words(1024)[0], pattern(0, 0), "{class:?}: alias read");
        area.words(1024)[5] = 0xfeed_beef;
        assert_eq!(area.words(0)[5], 0xfeed_beef, "{class:?}: write through the alias is seen at slot 0");
        assert_eq!(area2.words((order[0].0 - run.first.0) as usize)[5], 0xfeed_beef);
        let stats = pool.stats();
        eprintln!("coherence {class:?}: {stats:?}");
        assert_eq!(stats.pages_mapped, 1024 + 1 + 1024);
        // Unmap puts no-access memory back; the table forgets the slots.
        // SAFETY: the areas belong to this test.
        unsafe {
            assert_eq!(pool.unmap(area.slot(0), 1025, Restore::NoAccess).unwrap(), 1025);
            assert_eq!(pool.unmap(area2.slot(0), 1024, Restore::NoAccess).unwrap(), 1024);
        }
        assert!(pool.page_at(area.slot(3) as u64).is_none());
        pool.free_pages(run).unwrap();
    }
}

#[test]
fn gpu_round_trip() {
    let Some(gpu) = gpu_or_skip("gpu round trip") else { return };
    for class in PageClass::ALL {
        let cfg = match class {
            PageClass::S => PoolConfig { s_bytes: 64 * MIB, v_bytes: 0, ..Default::default() },
            PageClass::V => PoolConfig { s_bytes: 0, v_bytes: 64 * MIB, ..Default::default() },
        };
        let area = Area::new(1024 + 1);
        let Some(pool) = pool_or_skip("gpu round trip", &gpu, cfg) else { continue };
        let run = pool.alloc_pages(class, 1024).unwrap();
        let order = map_shuffled_with_alias(&pool, &area, run, 7);
        let buffer = pool.class_buffer(class).unwrap();

        // CPU writes through the shuffled mapping.
        for slot in 0..1024 {
            for (w, x) in area.words(slot).iter_mut().enumerate() {
                *x = pattern(slot, w);
            }
        }
        // The GPU copies the whole pool buffer to host memory; bytes must be in pool order.
        let mut host = HostBuffer::new(&gpu, 64 * MIB as usize).unwrap();
        host.bytes_mut().fill(0);
        gpu.one_shot(|dev, cb| {
            let r = [vk::BufferCopy { src_offset: 0, dst_offset: 0, size: 64 * MIB }];
            // SAFETY: both buffers are live and large enough; the command buffer is recording.
            unsafe { dev.cmd_copy_buffer(cb, buffer, host.buffer, &r) };
        })
        .unwrap();
        let mut wrong = 0usize;
        for (slot, page) in order.iter().enumerate() {
            let p = (page.0 - run.first.0) as usize;
            let bytes = &host.bytes()[p * PAGE_U..(p + 1) * PAGE_U];
            for (w, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
                if u64::from_le_bytes(*chunk) != pattern(slot, w) {
                    wrong += 1;
                }
            }
        }
        assert_eq!(wrong, 0, "{class:?}: words that differ in pool order after the GPU copy");

        // The GPU writes into the page of slot 0 (which the alias also shows); the CPU sees it through both.
        let target = (order[0].0 - run.first.0) as u64 * PAGE_SIZE;
        for (i, b) in host.bytes_mut()[..PAGE_U].iter_mut().enumerate() {
            *b = (i as u8) ^ 0xa5;
        }
        gpu.one_shot(|dev, cb| {
            let r = [vk::BufferCopy { src_offset: 0, dst_offset: target, size: PAGE_SIZE }];
            // SAFETY: as above.
            unsafe { dev.cmd_copy_buffer(cb, host.buffer, buffer, &r) };
        })
        .unwrap();
        for through in [0usize, 1024] {
            // SAFETY: the slot is mapped; reading bytes of mapped memory.
            let bytes = unsafe { std::slice::from_raw_parts(area.slot(through), PAGE_U) };
            let ok = bytes.iter().enumerate().all(|(i, &b)| b == (i as u8) ^ 0xa5);
            assert!(ok, "{class:?}: GPU write not seen through slot {through}");
        }
        eprintln!("gpu round trip {class:?}: ok, {:?}", pool.stats());
        // SAFETY: the area belongs to this test.
        unsafe { pool.unmap(area.slot(0), 1025, Restore::NoAccess).unwrap() };
        pool.free_pages(run).unwrap();
    }
}

#[test]
fn resolve_contiguous_scattered_and_unmapped() {
    let Some(gpu) = gpu_or_skip("resolve") else { return };
    let Some(pool) = pool_or_skip("resolve", &gpu, PoolConfig { s_bytes: 16 * MIB, v_bytes: 16 * MIB, ..Default::default() }) else { return };
    let area = Area::new(64);
    let s = pool.alloc_pages(PageClass::S, 16).unwrap();
    let v = pool.alloc_pages(PageClass::V, 4).unwrap();
    let sb = pool.class_buffer(PageClass::S).unwrap();
    let vb = pool.class_buffer(PageClass::V).unwrap();
    let base = area.slot(0) as u64;
    let p = |i: u32| PageIndex(s.first.0 + i);
    // SAFETY: the area belongs to this test.
    unsafe {
        // Slots 0..4 show pool pages 0..4 of a run: contiguous.
        pool.map_run(PageRun { count: 4, ..s }, area.slot(0)).unwrap();
        // Slots 8..12 show pages 5, 3, 9, 10: three pieces.
        pool.map_pages(PageClass::S, &[p(5), p(3), p(9), p(10)], area.slot(8)).unwrap();
        // Slot 16 shows page 0 again (alias); slot 17 shows a V page.
        pool.map_pages(PageClass::S, &[p(0)], area.slot(16)).unwrap();
        pool.map_pages(PageClass::V, &[v.first], area.slot(17)).unwrap();
    }
    match pool.resolve(base + 100, 3 * PAGE_SIZE).unwrap() {
        Resolved::Contiguous(seg) => {
            assert_eq!(seg.class, PageClass::S);
            assert_eq!(seg.buffer, sb);
            assert_eq!(seg.offset, s.first.byte_offset() + 100);
            assert_eq!(seg.len, 3 * PAGE_SIZE);
            assert_eq!(seg.address, base + 100);
        }
        other => panic!("expected contiguous, got {other:?}"),
    }
    let r = pool.resolve(base + 8 * PAGE_SIZE + 10, 4 * PAGE_SIZE - 20).unwrap();
    assert!(!r.contiguous());
    let segs = r.segments();
    assert_eq!(segs.len(), 3);
    assert_eq!((segs[0].offset, segs[0].len), (p(5).byte_offset() + 10, PAGE_SIZE - 10));
    assert_eq!((segs[1].offset, segs[1].len), (p(3).byte_offset(), PAGE_SIZE));
    assert_eq!((segs[2].offset, segs[2].len), (p(9).byte_offset(), 2 * PAGE_SIZE - 10));
    assert_eq!(segs[2].address, base + 10 * PAGE_SIZE);
    assert_eq!(segs.iter().map(|s| s.len).sum::<u64>(), 4 * PAGE_SIZE - 20);
    // A range that ends in an aliased page is not contiguous with the slots before it.
    let r = pool.resolve(base + 3 * PAGE_SIZE, PAGE_SIZE).unwrap();
    assert!(r.contiguous());
    // Two classes in one range.
    let r = pool.resolve(base + 16 * PAGE_SIZE, 2 * PAGE_SIZE).unwrap();
    assert!(!r.contiguous());
    assert_eq!((r.segments()[0].class, r.segments()[0].buffer), (PageClass::S, sb));
    assert_eq!((r.segments()[1].class, r.segments()[1].buffer), (PageClass::V, vb));
    // A hole.
    assert!(matches!(pool.resolve(base + 3 * PAGE_SIZE, 2 * PAGE_SIZE), Err(PoolError::Unmapped(a)) if a == base + 4 * PAGE_SIZE));
    assert!(matches!(pool.resolve(base, 0), Err(PoolError::EmptyRange)));
    // Remapping a slot replaces it.
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_pages(PageClass::S, &[p(7)], area.slot(1)).unwrap() };
    assert!(!pool.resolve(base, 2 * PAGE_SIZE).unwrap().contiguous());
    // SAFETY: as above.
    unsafe { pool.unmap(area.slot(0), 64, Restore::NoAccess).unwrap() };
    assert!(matches!(pool.resolve(base, 1), Err(PoolError::Unmapped(_))));
}

#[test]
fn free_and_reuse() {
    let Some(gpu) = gpu_or_skip("free and reuse") else { return };
    let Some(pool) = pool_or_skip("free and reuse", &gpu, PoolConfig { s_bytes: 8 * MIB, v_bytes: 0, ..Default::default() }) else { return };
    assert_eq!(pool.class_pages(PageClass::S), 128);
    assert_eq!(pool.class_pages(PageClass::V), 0);
    assert!(matches!(pool.alloc_pages(PageClass::V, 1), Err(PoolError::NoSuchClass(PageClass::V))));
    let a = pool.alloc_pages(PageClass::S, 8).unwrap();
    let b = pool.alloc_pages(PageClass::S, 8).unwrap();
    assert_eq!((a.first.0, b.first.0), (0, 8));
    pool.free_pages(a).unwrap();
    let a2 = pool.alloc_pages(PageClass::S, 8).unwrap();
    assert_eq!(a2, a, "the freed run is reused first");
    assert!(matches!(pool.free_pages(PageRun { count: 4, ..a }), Ok(())));
    assert!(matches!(pool.free_pages(PageRun { count: 4, ..a }), Err(PoolError::NotAllocated { .. })));
    // Mapped pages cannot be freed.
    let area = Area::new(8);
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_pages(PageClass::S, &[PageIndex(b.first.0)], area.slot(0)).unwrap() };
    assert!(matches!(pool.free_pages(b), Err(PoolError::StillMapped { page: 8, .. })));
    // SAFETY: as above.
    unsafe { pool.unmap(area.slot(0), 1, Restore::NoAccess).unwrap() };
    pool.free_pages(b).unwrap();
    // Everything merges back into one run.
    pool.free_pages(PageRun { first: PageIndex(4), count: 4, ..a }).unwrap();
    let all = pool.alloc_pages(PageClass::S, 128).unwrap();
    assert_eq!(all.first, PageIndex(0));
    assert!(matches!(pool.alloc_pages(PageClass::S, 1), Err(PoolError::OutOfPages { largest: 0, .. })));
    // Bad requests change nothing.
    assert!(matches!(pool.alloc_pages(PageClass::S, 0), Err(PoolError::EmptyRange)));
    // SAFETY: misaligned address is rejected before any mapping call.
    let bad = unsafe { pool.map_pages(PageClass::S, &[PageIndex(0)], (area.slot(0) as usize + 4096) as *mut u8) };
    assert!(matches!(bad, Err(PoolError::BadAddress(_))));
}
