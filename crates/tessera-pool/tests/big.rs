//! The scale test (milestone 1): a class S pool of 10 GiB built from chunks of at most 4 GiB minus
//! 64 KiB, every page mapped shuffled into a reserved range with its sparse bind, a sample of pages
//! checked in both directions through the sparse buffer, everything freed.
//!
//! Runs only with `TESSERA_BIG=1` (it pins 10 GiB of system memory). `TESSERA_BIG_GIB=<n>` picks another
//! size for a dry run. Run it in release mode for meaningful times:
//! `TESSERA_BIG=1 cargo test --release -p tessera-pool --test big -- --nocapture`.

mod common;
use common::*;
use std::time::Instant;
use tessera_pool::*;

fn mem_available_kib() -> u64 {
    let s = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    s.lines().find_map(|l| l.strip_prefix("MemAvailable:")).and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok()).unwrap_or(0)
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

#[test]
fn ten_gib_class_s_pool_with_the_sparse_mirror() {
    if std::env::var("TESSERA_BIG").as_deref() != Ok("1") {
        eprintln!("SKIP big pool: set TESSERA_BIG=1 to run it");
        return;
    }
    let gib: u64 = std::env::var("TESSERA_BIG_GIB").ok().and_then(|s| s.parse().ok()).unwrap_or(10);
    let bytes = gib << 30;
    let avail = mem_available_kib() * 1024;
    eprintln!("big: MemAvailable before: {} MiB; pool {gib} GiB", avail >> 20);
    if avail < bytes + (4 << 30) {
        eprintln!("SKIP big pool: MemAvailable is less than the pool plus 4 GiB");
        return;
    }
    let Some(gpu) = gpu_or_skip("big") else { return };
    let pages = (bytes / PAGE_SIZE) as usize;
    let area = Area::new(pages);
    let cfg = PoolConfig { s_bytes: bytes, mirror_base: area.addr(0), mirror_span: area.len as u64, ..Default::default() };
    let t = Instant::now();
    let Some(pool) = pool_or_skip("big", &gpu, cfg) else { return };
    eprintln!("big: pool created (first chunk and the sparse buffer): {:.1} ms", ms(t));
    let ppc = pool.pages_per_chunk(PageClass::S);
    eprintln!("big: {} pages, {} per chunk, chunk bytes {}", pool.class_pages(PageClass::S), ppc, ppc as u64 * PAGE_SIZE);
    assert_eq!(pool.class_pages(PageClass::S) as usize, pages);
    assert!(ppc as u64 * PAGE_SIZE <= MAX_CHUNK_BYTES);

    let t = Instant::now();
    let mut order = alloc_all(&pool, PageClass::S, pages as u32, ppc);
    eprintln!("big: allocated {} pages in runs of at most {ppc}, creating {} chunks: {:.1} ms", order.len(), pool.stats().chunks, ms(t));
    shuffle(&mut order, 42);

    let t = Instant::now();
    // SAFETY: the area is reserved by this test and used by nothing else.
    unsafe { pool.map_pages(PageClass::S, &order, area.slot(0)).unwrap() };
    let map_ms = ms(t);
    let st = pool.stats();
    eprintln!("big: map {} shuffled pages: {:.1} ms ({:.2} us a page), {} mmap calls, {} binds pending", pages, map_ms, map_ms * 1e3 / pages as f64, st.map_calls, pool.pending_binds());
    let t = Instant::now();
    let info = pool.flush_binds_blocking().unwrap();
    let flush_ms = ms(t);
    eprintln!("big: flush {} pending binds as {} sparse binds, blocking: {:.1} ms ({:.2} us a page); map + bind {:.1} ms", info.pending, info.binds, flush_ms, flush_ms * 1e3 / pages as f64, map_ms + flush_ms);

    // Coherence on a sample, CPU to GPU and GPU to CPU, through the sparse buffer.
    const SAMPLE: usize = 256;
    let mut slots: Vec<usize> = (0..pages).collect();
    shuffle(&mut slots, 7);
    slots.truncate(SAMPLE);
    slots.sort();
    // Include the first and last slot, which sit at the two ends of the sparse buffer.
    slots[0] = 0;
    slots[SAMPLE - 1] = pages - 1;
    for &s in &slots {
        area.words(s)[0] = pattern(s, 0);
        area.words(s)[PAGE_U / 8 - 1] = pattern(s, 1);
    }
    let mut host = HostBuffer::new(&gpu, SAMPLE * PAGE_U).unwrap();
    host.bytes_mut().fill(0);
    let t = Instant::now();
    pool.submit_synced(|dev, cb| {
        let regions: Vec<vk::BufferCopy> = slots.iter().enumerate().map(|(i, &s)| vk::BufferCopy { src_offset: s as u64 * PAGE_SIZE, dst_offset: (i * PAGE_U) as u64, size: PAGE_SIZE }).collect();
        let (buf, _) = pool.gpu_view(area.addr(0), PAGE_SIZE).unwrap();
        // SAFETY: both buffers are live and the regions lie inside them; the command buffer is recording.
        unsafe { dev.cmd_copy_buffer(cb, buf, host.buffer, &regions) };
    })
    .unwrap();
    eprintln!("big: GPU copy of {SAMPLE} sampled pages out of the sparse buffer: {:.2} ms", ms(t));
    let mut wrong = 0;
    for (i, &s) in slots.iter().enumerate() {
        let w: &[u8] = &host.bytes()[i * PAGE_U..(i + 1) * PAGE_U];
        let first = u64::from_le_bytes(w[..8].try_into().unwrap());
        let last = u64::from_le_bytes(w[PAGE_U - 8..].try_into().unwrap());
        if first != pattern(s, 0) || last != pattern(s, 1) {
            wrong += 1;
        }
    }
    eprintln!("big: CPU wrote, GPU read: {wrong} of {SAMPLE} sampled pages wrong");
    assert_eq!(wrong, 0);
    for (i, &s) in slots.iter().enumerate() {
        let b = &mut host.bytes_mut()[i * PAGE_U..(i + 1) * PAGE_U];
        b[..8].copy_from_slice(&pattern(s, 2).to_le_bytes());
        b[PAGE_U - 8..].copy_from_slice(&pattern(s, 3).to_le_bytes());
    }
    pool.submit_synced(|dev, cb| {
        let regions: Vec<vk::BufferCopy> = slots.iter().enumerate().map(|(i, &s)| vk::BufferCopy { src_offset: (i * PAGE_U) as u64, dst_offset: s as u64 * PAGE_SIZE, size: PAGE_SIZE }).collect();
        let (buf, _) = pool.gpu_view(area.addr(0), PAGE_SIZE).unwrap();
        // SAFETY: as above.
        unsafe { dev.cmd_copy_buffer(cb, host.buffer, buf, &regions) };
    })
    .unwrap();
    let wrong = slots.iter().filter(|&&s| area.words(s)[0] != pattern(s, 2) || area.words(s)[PAGE_U / 8 - 1] != pattern(s, 3)).count();
    eprintln!("big: GPU wrote, CPU read: {wrong} of {SAMPLE} sampled pages wrong");
    assert_eq!(wrong, 0);
    // The reverse information knows where a sampled page is.
    let page = order[slots[3]];
    assert_eq!(pool.mappings_of(PageClass::S, page), vec![area.addr(slots[3])]);
    assert!(matches!(pool.free_pages(PageRun { class: PageClass::S, first: PageIndex(0), count: 1 }), Err(PoolError::StillMapped { .. })));
    eprintln!("big: MemAvailable with everything mapped: {} MiB", mem_available_kib() >> 10);

    let t = Instant::now();
    // SAFETY: the area belongs to this test.
    let n = unsafe { pool.unmap(area.slot(0), pages as u32, Restore::NoAccess).unwrap() };
    let unmap_ms = ms(t);
    let t = Instant::now();
    let info = pool.flush_binds_blocking().unwrap();
    eprintln!("big: unmap {n} slots: {unmap_ms:.1} ms; flush of the unbinds ({} pending, {} sent) blocking: {:.1} ms", info.pending, info.binds, ms(t));
    assert_eq!(pool.mapped_slots(), 0);
    let t = Instant::now();
    let mut first = 0u32;
    while (first as usize) < pages {
        let count = ppc.min(pages as u32 - first);
        pool.free_pages(PageRun { class: PageClass::S, first: PageIndex(first), count }).unwrap();
        first += count;
    }
    eprintln!("big: free_pages of every run: {:.2} ms", ms(t));
    assert!(pool.alloc_pages(PageClass::S, ppc).is_ok(), "freed runs can be allocated again");
    let t = Instant::now();
    drop(pool);
    eprintln!("big: pool dropped (device memory freed): {:.1} ms; MemAvailable after: {} MiB", ms(t), mem_available_kib() >> 10);
}
