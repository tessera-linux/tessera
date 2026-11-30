//! Tests of chunks, the page table, the reverse information and the sparse mirror. Each skips when
//! Vulkan or sparse binding is not usable.

mod common;
use common::*;
use std::time::Instant;
use tessera_pool::*;

const CHUNK: u64 = MIB; // 16 pages
const CHUNK_PAGES: u32 = 16;

#[test]
fn chunks_are_lazy_and_runs_stay_inside_one() {
    let Some(gpu) = gpu_or_skip("chunks") else { return };
    for class in PageClass::ALL {
        let cfg = match class {
            PageClass::S => PoolConfig { s_bytes: 8 * MIB, chunk_bytes: CHUNK, ..Default::default() },
            PageClass::V => PoolConfig { v_bytes: 8 * MIB, chunk_bytes: CHUNK, ..Default::default() },
        };
        let area = Area::new(256);
        let Some(pool) = pool_or_skip("chunks", &gpu, cfg) else { continue };
        assert_eq!(pool.class_pages(class), 128);
        assert_eq!(pool.pages_per_chunk(class), CHUNK_PAGES);
        assert_eq!(pool.stats().chunks, 1, "only the first chunk exists");
        assert!(pool.chunk_buffer(class, 1).is_none());
        // A run longer than a chunk cannot be contiguous in one buffer.
        assert!(matches!(pool.alloc_pages_in_chunk(class, 17), Err(PoolError::OutOfPages { largest: 16, .. })));
        let a = pool.alloc_pages_in_chunk(class, 10).unwrap();
        let b = pool.alloc_pages_in_chunk(class, 10).unwrap();
        assert_eq!((a.first.0, b.first.0), (0, 16), "the second run does not straddle the boundary at page 16");
        assert_eq!(pool.stats().chunks, 2);
        let b0 = pool.chunk_buffer(class, 0).unwrap();
        let b1 = pool.chunk_buffer(class, 1).unwrap();
        assert_ne!(b0, b1);
        // Pages 9 and 16 are neighbours in the title's address space only: two buffers.
        // SAFETY: the area belongs to this test.
        unsafe {
            pool.map_pages(class, &[PageIndex(8), PageIndex(9), PageIndex(16), PageIndex(17)], area.slot(0)).unwrap();
        }
        let r = pool.resolve(area.addr(0), 4 * PAGE_SIZE).unwrap();
        assert_eq!(r.segments().len(), 2, "{class:?}");
        assert_eq!((r.segments()[0].buffer, r.segments()[0].offset, r.segments()[0].len), (b0, 8 * PAGE_SIZE, 2 * PAGE_SIZE));
        assert_eq!((r.segments()[1].buffer, r.segments()[1].offset, r.segments()[1].len), (b1, 0, 2 * PAGE_SIZE));
        // Both are mapped from different file descriptors and stay coherent.
        for s in 0..4 {
            area.words(s)[0] = pattern(s, 0);
        }
        // SAFETY: as above.
        unsafe { pool.map_pages(class, &[PageIndex(16)], area.slot(10)).unwrap() };
        assert_eq!(area.words(10)[0], pattern(2, 0), "{class:?}: alias across chunks");
        // Reverse information.
        let mut at = pool.mappings_of(class, PageIndex(16));
        at.sort();
        assert_eq!(at, vec![area.addr(2), area.addr(10)]);
        assert_eq!(pool.mappings_of(class, PageIndex(9)), vec![area.addr(1)]);
        assert!(pool.mappings_of(class, PageIndex(0)).is_empty());
        assert_eq!(pool.mapped_slots(), 5);
        // free refuses a mapped page and says where.
        match pool.free_pages(b) {
            Err(PoolError::StillMapped { page: 16, address, .. }) => assert!(address == area.addr(2) || address == area.addr(10)),
            other => panic!("{other:?}"),
        }
        // Unmapping one alias keeps the other in the reverse information.
        // SAFETY: as above.
        unsafe { pool.unmap(area.slot(2), 1, Restore::NoAccess).unwrap() };
        assert_eq!(pool.mappings_of(class, PageIndex(16)), vec![area.addr(10)]);
        // SAFETY: as above.
        unsafe { pool.unmap(area.slot(0), 16, Restore::NoAccess).unwrap() };
        assert_eq!(pool.mapped_slots(), 0);
        // Freed neighbours merge inside a chunk but not across the boundary.
        pool.free_pages(a).unwrap();
        pool.free_pages(b).unwrap();
        assert!(matches!(pool.alloc_pages_in_chunk(class, 17), Err(PoolError::OutOfPages { largest: 16, .. })));
        assert_eq!(pool.alloc_pages_in_chunk(class, 16).unwrap().first.0, 0);
    }
}

#[test]
fn page_table_resolves_far_apart_addresses() {
    let Some(gpu) = gpu_or_skip("table") else { return };
    let Some(pool) = pool_or_skip("table", &gpu, PoolConfig { s_bytes: 4 * MIB, chunk_bytes: CHUNK, ..Default::default() }) else { return };
    let run = pool.alloc_pages(PageClass::S, 4).unwrap();
    // Two areas reserved apart from each other; a lookup in one never sees the other.
    let a = Area::new(4);
    let b = Area::new(4);
    // SAFETY: the areas belong to this test.
    unsafe {
        pool.map_run(run, a.slot(0)).unwrap();
        pool.map_pages(PageClass::S, &[PageIndex(2)], b.slot(3)).unwrap();
    }
    assert_eq!(pool.page_at(a.addr(3) + 123), Some((PageClass::S, PageIndex(3))));
    assert_eq!(pool.page_at(b.addr(3)), Some((PageClass::S, PageIndex(2))));
    assert_eq!(pool.page_at(b.addr(0)), None);
    assert_eq!(pool.page_at(1 << 60), None);
    // SAFETY: a null and a too-high address are refused before any mapping call.
    unsafe {
        assert!(matches!(pool.map_pages(PageClass::S, &[PageIndex(0)], std::ptr::null_mut()), Err(PoolError::BadAddress(0))));
        assert!(matches!(pool.map_pages(PageClass::S, &[PageIndex(0)], (1u64 << 47) as *mut u8), Err(PoolError::BadAddress(_))));
        pool.unmap(a.slot(0), 4, Restore::NoAccess).unwrap();
        pool.unmap(b.slot(3), 1, Restore::NoAccess).unwrap();
    }
}

fn sparse_cfg(class: PageClass, area: &Area, pages: u64) -> PoolConfig {
    let mut c = PoolConfig { chunk_bytes: CHUNK, mirror_base: area.addr(0), mirror_span: area.len as u64, ..Default::default() };
    match class {
        PageClass::S => c.s_bytes = pages * PAGE_SIZE,
        PageClass::V => c.v_bytes = pages * PAGE_SIZE,
    }
    c
}

/// Copies `len` bytes at sparse offset `off` into a host buffer through the mirror and returns it.
fn read_back(pool: &Pool, host: &mut HostBuffer, off: u64, len: u64, address: u64) {
    let (buf, o) = pool.gpu_view(address + off, len).unwrap();
    host.bytes_mut().fill(0xee);
    pool.submit_synced(|dev, cb| {
        let r = [vk::BufferCopy { src_offset: o, dst_offset: 0, size: len }];
        // SAFETY: both buffers are live and large enough; the command buffer is recording.
        unsafe { dev.cmd_copy_buffer(cb, buf, host.buffer, &r) };
    })
    .unwrap();
}

#[test]
fn sparse_mirror_shows_title_order_aliases_and_unmaps() {
    let Some(gpu) = gpu_or_skip("mirror") else { return };
    for class in PageClass::ALL {
        const N: usize = 128;
        let area = Area::new(N + 8);
        let Some(pool) = pool_or_skip("mirror", &gpu, sparse_cfg(class, &area, N as u64)) else { continue };
        let mut order = alloc_all(&pool, class, N as u32, CHUNK_PAGES);
        assert_eq!(pool.stats().chunks, 8);
        shuffle(&mut order, 3);
        // SAFETY: the area belongs to this test.
        unsafe {
            pool.map_pages(class, &order, area.slot(0)).unwrap();
            pool.map_pages(class, &order[..1], area.slot(N)).unwrap();
        }
        assert_eq!(pool.pending_binds(), N + 1);
        for s in 0..N {
            area.words(s)[0] = pattern(s, 0);
            area.words(s)[PAGE_U / 8 - 1] = pattern(s, 1);
        }
        let mut host = HostBuffer::new(&gpu, (N + 1) * PAGE_U).unwrap();
        read_back(&pool, &mut host, 0, ((N + 1) * PAGE_U) as u64, area.addr(0));
        let words: Vec<u64> = le_words(host.bytes());
        let wrong = (0..N).filter(|&s| words[s * PAGE_U / 8] != pattern(s, 0) || words[(s + 1) * PAGE_U / 8 - 1] != pattern(s, 1)).count();
        assert_eq!(wrong, 0, "{class:?}: pages out of title order");
        assert_eq!(words[N * PAGE_U / 8], pattern(0, 0), "{class:?}: alias page");
        assert_eq!(pool.pending_binds(), 0);
        // Remapped slot shows the new page, unmapped slots read as zeros.
        // SAFETY: as above.
        unsafe {
            pool.map_pages(class, &[order[5]], area.slot(7)).unwrap();
            pool.unmap(area.slot(20), 4, Restore::NoAccess).unwrap();
        }
        read_back(&pool, &mut host, 0, (N * PAGE_U) as u64, area.addr(0));
        let words: Vec<u64> = le_words(host.bytes());
        assert_eq!(words[7 * PAGE_U / 8], pattern(5, 0), "{class:?}: remap");
        for s in 20..24 {
            assert_eq!(words[s * PAGE_U / 8], 0, "{class:?}: unbound slot {s} reads zeros");
        }
        assert_eq!(words[19 * PAGE_U / 8], pattern(19, 0));
        // Range checks.
        assert!(matches!(pool.gpu_view(area.addr(0), area.len as u64 + 1), Err(PoolError::OutsideMirror { .. })));
        assert!(pool.gpu_view(area.addr(3) + 10, 100).is_ok());
        assert_eq!(pool.gpu_view(area.addr(3) + 10, 100).unwrap().1, 3 * PAGE_SIZE + 10);
        eprintln!("mirror {class:?}: ok {:?}", pool.stats());
        // SAFETY: as above.
        unsafe { pool.unmap(area.slot(0), (N + 8) as u32, Restore::NoAccess).unwrap() };
    }
}

#[test]
fn flush_merges_adjacent_pages_and_keeps_the_last_bind() {
    let Some(gpu) = gpu_or_skip("merge") else { return };
    let area = Area::new(64);
    let Some(pool) = pool_or_skip("merge", &gpu, sparse_cfg(PageClass::S, &area, 32)) else { return };
    let run = pool.alloc_pages(PageClass::S, 16).unwrap();
    // SAFETY: the area belongs to this test.
    unsafe {
        pool.map_run(run, area.slot(0)).unwrap(); // 16 consecutive pages
        pool.map_pages(PageClass::S, &[PageIndex(3)], area.slot(0)).unwrap(); // slot 0 bound twice
    }
    let info = pool.flush_binds_blocking().unwrap();
    assert_eq!(info.pending, 17);
    assert_eq!(info.binds, 2, "slot 0 on its own (last bind wins), slots 1..16 merged");
    let none = pool.flush_binds().unwrap();
    assert_eq!(none.pending, 0);
    // SAFETY: as above.
    unsafe { pool.unmap(area.slot(0), 16, Restore::NoAccess).unwrap() };
}

#[test]
fn bind_flush_cost_and_ordering() {
    let Some(gpu) = gpu_or_skip("bind cost") else { return };
    const MAXN: usize = 4096;
    let area = Area::new(MAXN + 16);
    let mut cfg = sparse_cfg(PageClass::S, &area, MAXN as u64 + 16);
    cfg.chunk_bytes = 64 * MIB;
    let Some(pool) = pool_or_skip("bind cost", &gpu, cfg) else { return };
    let mut pages = alloc_all(&pool, PageClass::S, MAXN as u32 + 16, 1024);
    shuffle(&mut pages, 11);
    // Start state: slot i shows pages[i]; two rotations of the list give scattered rebinds.
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_pages(PageClass::S, &pages[..MAXN], area.slot(0)).unwrap() };
    let t = Instant::now();
    let first = pool.flush_binds_blocking().unwrap();
    eprintln!("initial {} binds ({} sent), blocking: {:.1} ms", first.pending, first.binds, t.elapsed().as_secs_f64() * 1e3);
    let mut turn = 0usize;
    for n in [1usize, 16, 256, 4096] {
        let (mut async_us, mut block_us) = ([0.0; 3], [0.0; 3]);
        let mut merged = 0;
        for run in 0..3 {
            for blocking in [false, true] {
                turn += 1;
                // Shift the pages so that slot i gets another, non-neighbouring page.
                let shifted: Vec<PageIndex> = (0..n).map(|i| pages[(i + turn * 7) % (MAXN + 16)]).collect();
                // SAFETY: as above.
                unsafe { pool.map_pages(PageClass::S, &shifted, area.slot(0)).unwrap() };
                assert_eq!(pool.pending_binds(), n);
                let info = if blocking { pool.flush_binds_blocking() } else { pool.flush_binds() }.unwrap();
                merged = info.binds;
                if blocking {
                    block_us[run] = info.elapsed.as_secs_f64() * 1e6;
                } else {
                    async_us[run] = info.elapsed.as_secs_f64() * 1e6;
                    // Drain: a submission waits on the semaphore.
                    pool.submit_synced(|_, _| {}).unwrap();
                }
            }
        }
        eprintln!("flush of {n:5} pending binds ({merged} after merging): call returns in {} us; blocking until complete {} us", three(async_us), three(block_us));
    }

    // Does a bind have to complete before a submission that uses the range? Rebind slot 0 to a page that
    // the CPU tagged, flush without waiting, submit a copy of the range at once without the semaphore.
    // The copy runs in a fresh pool-independent submission on the same queue.
    let mut host = HostBuffer::new(&gpu, PAGE_U).unwrap();
    let tag_pages: Vec<PageIndex> = pages[MAXN..MAXN + 16].to_vec();
    let spare = Area::new(16);
    // SAFETY: the spare area belongs to this test and is not in the mirrored range.
    unsafe { pool.map_pages(PageClass::S, &tag_pages, spare.slot(0)).unwrap() };
    for k in 0..16 {
        spare.words(k)[0] = 0xdada_0000 + k as u64;
    }
    let (mut stale_unsynced, mut stale_synced) = (0, 0);
    const ITER: usize = 300;
    for iter in 0..ITER {
        for synced in [false, true] {
            let k = (iter * 5 + synced as usize) % 16;
            // SAFETY: as above.
            unsafe { pool.map_pages(PageClass::S, &[tag_pages[k]], area.slot(MAXN + 8)).unwrap() };
            pool.flush_binds().unwrap();
            let (buf, off) = pool.gpu_view(area.addr(MAXN + 8), PAGE_SIZE).unwrap();
            host.bytes_mut().fill(0);
            let waits: Vec<vk::Semaphore> = if synced { pool.take_bind_wait().into_iter().collect() } else { Vec::new() };
            gpu.one_shot_waiting(&waits, |dev, cb| {
                let r = [vk::BufferCopy { src_offset: off, dst_offset: 0, size: 8 }];
                // SAFETY: as in `read_back`.
                unsafe { dev.cmd_copy_buffer(cb, buf, host.buffer, &r) };
            })
            .unwrap();
            let got = u64::from_le_bytes(host.bytes()[..8].try_into().unwrap());
            if got != 0xdada_0000 + k as u64 {
                if synced { stale_synced += 1 } else { stale_unsynced += 1 }
            }
            // Drain whatever semaphore is left, then let the pool reuse them.
            pool.submit_synced(|_, _| {}).unwrap();
        }
    }
    eprintln!("bind then use, {ITER} rebinds each: copy saw the OLD binding without waiting on the bind: {stale_unsynced}; waiting on its semaphore: {stale_synced}");
    assert_eq!(stale_synced, 0, "a submission that waits on the bind semaphore must see the new binding");
    // SAFETY: as above.
    unsafe {
        pool.unmap(area.slot(0), (MAXN + 16) as u32, Restore::NoAccess).unwrap();
        pool.unmap(spare.slot(0), 16, Restore::NoAccess).unwrap();
    }
}

/// Cost of 4,096 scattered binds with and without `SPARSE_RESIDENCY` on the sparse buffer, measured in
/// one window (three runs each, alternating), and a correctness check of the no-residency buffer when
/// the whole range is bound.
#[test]
#[allow(clippy::needless_range_loop)]
fn residency_flag_changes_bind_cost() {
    let Some(gpu) = gpu_or_skip("residency") else { return };
    const N: usize = 4096;
    let mut costs = [[0.0f64; 3]; 2];
    for run in 0..3 {
        for (m, no_res) in [false, true].into_iter().enumerate() {
            let area = Area::new(N);
            let mut cfg = sparse_cfg(PageClass::S, &area, N as u64);
            cfg.chunk_bytes = 64 * MIB;
            cfg.mirror_no_residency = no_res;
            let Some(pool) = pool_or_skip("residency", &gpu, cfg) else { return };
            let mut pages = alloc_all(&pool, PageClass::S, N as u32, 1024);
            shuffle(&mut pages, 21 + run as u64);
            // SAFETY: the area belongs to this test.
            unsafe { pool.map_pages(PageClass::S, &pages, area.slot(0)).unwrap() };
            let info = pool.flush_binds_blocking().unwrap();
            costs[m][run] = info.elapsed.as_secs_f64() * 1e3;
            // Whole range bound: a copy out of the buffer sees title order either way.
            for s in [0usize, 17, N - 1] {
                area.words(s)[0] = pattern(s, 0);
            }
            let mut host = HostBuffer::new(&gpu, N * PAGE_U).unwrap();
            read_back(&pool, &mut host, 0, (N * PAGE_U) as u64, area.addr(0));
            for s in [0usize, 17, N - 1] {
                let w = u64::from_le_bytes(host.bytes()[s * PAGE_U..s * PAGE_U + 8].try_into().unwrap());
                assert_eq!(w, pattern(s, 0), "no_residency {no_res}: slot {s}");
            }
            // SAFETY: as above.
            unsafe { pool.unmap(area.slot(0), N as u32, Restore::NoAccess).unwrap() };
        }
    }
    eprintln!("4096 scattered binds, blocking flush, ms: with SPARSE_RESIDENCY {} ; without {}", three(costs[0]), three(costs[1]));
}
