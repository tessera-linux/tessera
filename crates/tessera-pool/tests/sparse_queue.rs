//! Tests of the mirror options (lazy binds, no unbinds, the dedicated bind queue, paced flushes) and
//! the cost table that `experiments/sparse-queue/README.md` quotes. Each skips when Vulkan or sparse
//! binding is not usable.

mod common;
use common::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tessera_pool::*;

fn cfg(area: &Area, pages: u64, chunk: u64) -> PoolConfig {
    PoolConfig { s_bytes: pages * PAGE_SIZE, chunk_bytes: chunk, mirror_base: area.addr(0), mirror_span: area.len as u64, ..Default::default() }
}

/// Reads the first word of each of `slots` through the mirror after making sure the pages are bound.
fn first_words(pool: &Pool, area: &Area, slots: &[usize]) -> Vec<u64> {
    let mut host = HostBuffer::new(pool.gpu(), slots.len() * 8).unwrap();
    host.bytes_mut().fill(0xee);
    let ranges: Vec<(u64, u64)> = slots.iter().map(|&s| (area.addr(s), 8)).collect();
    pool.ensure_bound_ranges(&ranges).unwrap();
    // Not the whole range: in lazy mode `gpu_view` binds every page of the range it is given.
    let (buf, base) = pool.gpu_view(area.addr(0), 8).unwrap();
    pool.submit_synced(|dev, cb| {
        let regions: Vec<vk::BufferCopy> = slots.iter().enumerate().map(|(i, &s)| vk::BufferCopy { src_offset: base + (s * PAGE_U) as u64, dst_offset: i as u64 * 8, size: 8 }).collect();
        // SAFETY: both buffers are live and the regions lie inside them; the command buffer is recording.
        unsafe { dev.cmd_copy_buffer(cb, buf, host.buffer, &regions) };
    })
    .unwrap();
    le_words(host.bytes())
}

fn all_options() -> Vec<MirrorOptions> {
    let mut v = Vec::new();
    for lazy in [false, true] {
        for skip_unbinds in [false, true] {
            for dedicated_queue in [false, true] {
                for shader_buffers in [true, false] {
                    v.push(MirrorOptions { lazy, skip_unbinds, dedicated_queue, shader_buffers });
                }
            }
        }
    }
    v
}

#[test]
fn every_option_combination_shows_the_title_pages() {
    let Some(gpu) = gpu_or_skip("options") else { return };
    eprintln!("options: bind queue family {:?}", gpu.bind_family);
    const N: usize = 96;
    for opts in all_options() {
        let area = Area::new(N + 8);
        let Some(pool) = Pool::with_gpu_options(gpu.clone(), &cfg(&area, 128, MIB), &opts).map(Some).unwrap_or_else(|e| panic!("{opts:?}: {e}")) else { return };
        let mut pages = alloc_all(&pool, PageClass::S, 128, 16);
        shuffle(&mut pages, 5);
        // SAFETY: the area belongs to this test.
        unsafe { pool.map_pages(PageClass::S, &pages[..N], area.slot(0)).unwrap() };
        // Tag every page through the CPU mapping, in title order.
        for s in 0..N {
            area.words(s)[0] = pattern(s, 0);
        }
        let slots: Vec<usize> = (0..N).collect();
        assert_eq!(first_words(&pool, &area, &slots), (0..N).map(|s| pattern(s, 0)).collect::<Vec<_>>(), "{opts:?}: map");
        if opts.lazy {
            assert_eq!(pool.mirror_stats().ensured_pages, N as u64, "{opts:?}");
        }
        // Remap slot 7 to a page that was never mapped; unmap slots 20..24.
        // SAFETY: as above.
        unsafe {
            pool.map_pages(PageClass::S, &[pages[N + 3]], area.slot(7)).unwrap();
            pool.unmap(area.slot(20), 4, Restore::NoAccess).unwrap();
        }
        area.words(7)[0] = 0x7777;
        let w = first_words(&pool, &area, &[7, 19, 20, 23, 24]);
        assert_eq!(w[0], 0x7777, "{opts:?}: remap shows the new page");
        assert_eq!(w[1], pattern(19, 0), "{opts:?}");
        let stale = if opts.skip_unbinds { [pattern(20, 0), pattern(23, 0)] } else { [0, 0] };
        assert_eq!(&w[2..4], &stale, "{opts:?}: unmapped slots read {}", if opts.skip_unbinds { "the old page (no unbind)" } else { "zeros" });
        assert_eq!(w[4], pattern(24, 0), "{opts:?}");
        // A slot unmapped and mapped again to its old page needs no new bind in lazy mode.
        // SAFETY: as above.
        unsafe { pool.map_pages(PageClass::S, &[pages[20]], area.slot(20)).unwrap() };
        assert_eq!(first_words(&pool, &area, &[20]), vec![pattern(20, 0)], "{opts:?}: remap to the old page");
        // SAFETY: as above.
        unsafe { pool.unmap(area.slot(0), N as u32, Restore::NoAccess).unwrap() };
    }
}

#[test]
fn lazy_mode_binds_only_what_is_used() {
    let Some(gpu) = gpu_or_skip("lazy") else { return };
    let area = Area::new(264);
    let opts = MirrorOptions { lazy: true, skip_unbinds: false, dedicated_queue: true, shader_buffers: true };
    let Some(pool) = pool_or_skip("lazy", &gpu, cfg(&area, 256, 4 * MIB)).and_then(|_| Pool::with_gpu_options(gpu.clone(), &cfg(&area, 256, 4 * MIB), &opts).ok()) else { return };
    let mut pages = alloc_all(&pool, PageClass::S, 256, 64);
    shuffle(&mut pages, 3);
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_pages(PageClass::S, &pages, area.slot(0)).unwrap() };
    assert_eq!(pool.pending_binds(), 0, "map queues nothing in lazy mode");
    // A range of 3 pages, starting in the middle of one: 4 slots.
    assert_eq!(pool.ensure_bound(area.addr(10) + 100, 3 * PAGE_SIZE).unwrap(), 4);
    assert_eq!(pool.pending_binds(), 4);
    assert_eq!(pool.ensure_bound(area.addr(10), PAGE_SIZE).unwrap(), 0, "already queued");
    // Slots the title has not mapped are skipped, not an error.
    assert_eq!(pool.ensure_bound(area.addr(255), 3 * PAGE_SIZE).unwrap(), 1);
    assert!(matches!(pool.ensure_bound(area.addr(0), area.len as u64 + 1), Err(PoolError::OutsideMirror { .. })));
    let info = pool.flush_binds_blocking().unwrap();
    // Entries depend on the shuffle (neighbouring slots merge only when their pages neighbour), so only
    // the page count is exact.
    assert_eq!(info.pending, 5);
    assert!((1..=5).contains(&info.binds));
    // Unmapping a bound slot queues an unbind; unmapping one that was never bound queues nothing.
    // SAFETY: as above.
    unsafe {
        pool.unmap(area.slot(10), 1, Restore::NoAccess).unwrap();
        assert_eq!(pool.pending_binds(), 1);
        pool.unmap(area.slot(100), 5, Restore::NoAccess).unwrap();
        assert_eq!(pool.pending_binds(), 1, "slots that were never bound need no unbind");
    }
    // Remapped to another page, the slot is bound again on use.
    // SAFETY: as above.
    unsafe { pool.map_pages(PageClass::S, &[pages[200]], area.slot(11)).unwrap() };
    assert_eq!(pool.ensure_bound(area.addr(11), 8).unwrap(), 1);
    let s = pool.mirror_stats();
    eprintln!("lazy: {s:?}");
    assert_eq!(s.skipped_unbinds, 0);
}

#[test]
fn skip_unbinds_queues_none() {
    let Some(gpu) = gpu_or_skip("skip") else { return };
    let area = Area::new(72);
    let opts = MirrorOptions { skip_unbinds: true, ..MirrorOptions::default() };
    let Ok(pool) = Pool::with_gpu_options(gpu.clone(), &cfg(&area, 64, 4 * MIB), &opts) else { return };
    let run = pool.alloc_pages(PageClass::S, 64).unwrap();
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_run(run, area.slot(0)).unwrap() };
    assert_eq!(pool.pending_binds(), 64);
    pool.flush_binds_blocking().unwrap();
    // SAFETY: as above.
    unsafe { pool.unmap(area.slot(0), 64, Restore::NoAccess).unwrap() };
    assert_eq!(pool.pending_binds(), 0);
    assert_eq!(pool.mirror_stats().skipped_unbinds, 64);
}

#[test]
fn a_paced_burst_goes_on_beside_drawing_and_the_data_is_right() {
    let Some(gpu) = gpu_or_skip("paced") else { return };
    eprintln!("paced: bind queue family {:?}", gpu.bind_family);
    const N: usize = 2048;
    let area = Area::new(N + 8);
    let opts = MirrorOptions { dedicated_queue: true, ..MirrorOptions::default() };
    let mut c = cfg(&area, N as u64 + 8, 64 * MIB);
    c.s_bytes = (N as u64 + 8) * PAGE_SIZE;
    let Ok(pool) = Pool::with_gpu_options(gpu.clone(), &c, &opts) else { return };
    let mut pages = alloc_all(&pool, PageClass::S, N as u32 + 8, 1024);
    shuffle(&mut pages, 21);
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_pages(PageClass::S, &pages[..N], area.slot(0)).unwrap() };
    for s in 0..N {
        area.words(s)[0] = pattern(s, 0);
    }
    assert_eq!(pool.pending_binds(), N);
    let done = AtomicBool::new(false);
    let draws = AtomicU64::new(0);
    let worst_us = AtomicU64::new(0);
    let burst_ms = std::thread::scope(|sc| {
        let h = sc.spawn(|| {
            let t = Instant::now();
            let info = pool.flush_binds_paced(16, Duration::from_millis(1)).unwrap();
            done.store(true, Ordering::SeqCst);
            (info, t.elapsed().as_secs_f64() * 1e3)
        });
        // The "renderer": small submissions on the device's graphics queue, one after the other.
        let mut scratch = HostBuffer::new(&gpu, 4096).unwrap();
        scratch.bytes_mut().fill(1);
        while !done.load(Ordering::SeqCst) {
            let t = Instant::now();
            gpu.one_shot(|dev, cb| {
                let r = [vk::BufferCopy { src_offset: 0, dst_offset: 2048, size: 1024 }];
                // SAFETY: the buffer is live and the regions lie inside it; the command buffer is recording.
                unsafe { dev.cmd_copy_buffer(cb, scratch.buffer, scratch.buffer, &r) };
            })
            .unwrap();
            draws.fetch_add(1, Ordering::SeqCst);
            worst_us.fetch_max(t.elapsed().as_micros() as u64, Ordering::SeqCst);
        }
        let (info, ms) = h.join().unwrap();
        assert_eq!(info.pending, N);
        ms
    });
    eprintln!("paced: burst of {N} binds took {burst_ms:.0} ms; {} submissions ran meanwhile, slowest {} us", draws.load(Ordering::SeqCst), worst_us.load(Ordering::SeqCst));
    assert!(draws.load(Ordering::SeqCst) >= 5, "drawing went on during the burst");
    assert_eq!(pool.pending_binds(), 0);
    // The last chunk signalled the semaphore that submit_synced waits on: every page reads right.
    let slots: Vec<usize> = (0..N).collect();
    assert_eq!(first_words(&pool, &area, &slots), (0..N).map(|s| pattern(s, 0)).collect::<Vec<_>>());
    assert!(pool.stats().flushes >= 1);
    assert!(pool.mirror_stats().paced_chunks >= (N / 16) as u64 - 1 || pool.stats().binds_sent < N as u64, "merging may shorten the list");
}

#[test]
fn an_unpaced_flush_after_a_paced_one_orders_after_it() {
    let Some(gpu) = gpu_or_skip("paced order") else { return };
    let area = Area::new(72);
    let Ok(pool) = Pool::with_gpu_options(gpu.clone(), &cfg(&area, 64, 4 * MIB), &MirrorOptions { dedicated_queue: true, ..Default::default() }) else { return };
    let mut pages = alloc_all(&pool, PageClass::S, 64, 8);
    shuffle(&mut pages, 4);
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_pages(PageClass::S, &pages[..32], area.slot(0)).unwrap() };
    for s in 0..32 {
        area.words(s)[0] = pattern(s, 0);
    }
    pool.flush_binds_paced(4, Duration::from_micros(200)).unwrap();
    // Remap four slots, flush normally.
    // SAFETY: as above.
    unsafe { pool.map_pages(PageClass::S, &pages[40..44], area.slot(8)).unwrap() };
    for s in 8..12 {
        area.words(s)[0] = 0x1000 + s as u64;
    }
    let w = first_words(&pool, &area, &[7, 8, 9, 10, 11, 12]);
    assert_eq!(w, vec![pattern(7, 0), 0x1008, 0x1009, 0x100a, 0x100b, pattern(12, 0)]);
}

// ---- cost table -------------------------------------------------------------------------------------

struct Config {
    name: &'static str,
    opts: MirrorOptions,
    no_residency: bool,
}

fn configs() -> Vec<Config> {
    let d = MirrorOptions::default();
    vec![
        Config { name: "default (eager, graphics queue)", opts: d, no_residency: false },
        Config { name: "eager + dedicated queue", opts: MirrorOptions { dedicated_queue: true, ..d }, no_residency: false },
        Config { name: "eager + no UNIFORM/STORAGE usage", opts: MirrorOptions { shader_buffers: false, ..d }, no_residency: false },
        Config { name: "eager + skip unbinds", opts: MirrorOptions { skip_unbinds: true, ..d }, no_residency: false },
        Config { name: "lazy", opts: MirrorOptions { lazy: true, ..d }, no_residency: false },
        Config { name: "lazy + skip unbinds + dedicated (recommended)", opts: MirrorOptions::recommended(), no_residency: false },
        Config { name: "recommended, no residency", opts: MirrorOptions::recommended(), no_residency: true },
    ]
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

/// One simulated frame: `changes` mapping changes (half maps, half unmaps for the ordinary frame; all
/// maps for a burst), then a draw that reads `touch` distinct mapped pages. Returns
/// (milliseconds in map and unmap calls, milliseconds in ensure + flush calls, milliseconds from the
/// start of the frame until the draw may start, and the cost of an empty synchronised submission, which
/// is part of the third number).
fn frame(gpu: &std::sync::Arc<Gpu>, c: &Config, burst: bool, touch: usize) -> Option<(f64, f64, f64, f64)> {
    const SLOTS: usize = 12288;
    let area = Area::new(SLOTS);
    let mut pc = cfg(&area, SLOTS as u64, 256 * MIB);
    pc.mirror_no_residency = c.no_residency;
    let pool = Pool::with_gpu_options(gpu.clone(), &pc, &c.opts).ok()?;
    let mut pages = alloc_all(&pool, PageClass::S, SLOTS as u32, 4096);
    shuffle(&mut pages, 9);
    // The title's earlier state: the first 4,096 slots are mapped and (eager modes) bound; the first
    // 1,024 of them were also used by earlier draws (lazy modes: bound).
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_pages(PageClass::S, &pages[..4096], area.slot(0)).unwrap() };
    let warm: Vec<(u64, u64)> = (0..1024).map(|s| (area.addr(s), 8)).collect();
    pool.ensure_bound_ranges(&warm).unwrap();
    pool.flush_binds_blocking().unwrap();
    pool.recycle_bind_semaphores();
    // What an empty synchronised submission costs on its own (command pool, fence, queue round trip).
    pool.submit_synced(|_, _| {}).unwrap(); // the first one also pays for first use of the queue
    let t = Instant::now();
    pool.submit_synced(|_, _| {}).unwrap();
    let base_ms = ms(t);
    let t0 = Instant::now();
    let t = Instant::now();
    // SAFETY: as above; every slot used lies inside the area.
    unsafe {
        if burst {
            // 4,736 maps of fresh slots (the old measurement of a cutscene frame); scattered pages.
            for (i, chunk) in pages[4096..4096 + 4736.min(SLOTS - 4096)].chunks(1).enumerate() {
                pool.map_pages(PageClass::S, chunk, area.slot(4096 + i)).unwrap();
            }
        } else {
            // 54 maps and 58 unmaps of single slots.
            for i in 0..54 {
                pool.map_pages(PageClass::S, &pages[4096 + i..4096 + i + 1], area.slot(4096 + i * 3)).unwrap();
            }
            for i in 0..58 {
                pool.unmap(area.slot(1024 + i * 7), 1, Restore::NoAccess).unwrap();
            }
        }
    }
    let map_ms = ms(t);
    // The draw reads `touch` pages spread over the mapped slots (not the warm ones only).
    let mapped_hi = if burst { 4096 + 4736.min(SLOTS - 4096) } else { 4096 };
    let t = Instant::now();
    let ranges: Vec<(u64, u64)> = (0..touch).map(|i| (area.addr((i * 37) % mapped_hi), 8)).filter(|&(a, _)| pool.page_at(a).is_some()).collect();
    pool.ensure_bound_ranges(&ranges).unwrap();
    pool.flush_binds().unwrap();
    let flush_ms = ms(t);
    pool.submit_synced(|_, _| {}).unwrap();
    let ready_ms = ms(t0);
    // SAFETY: as above.
    unsafe { pool.unmap(area.slot(0), SLOTS as u32, Restore::NoAccess).unwrap() };
    Some((map_ms, flush_ms, ready_ms, base_ms))
}

/// Prints the table of `experiments/sparse-queue/README.md` (about 35 s). Set `TESSERA_COST=1`.
#[test]
fn frame_cost_table() {
    if std::env::var("TESSERA_COST").as_deref() != Ok("1") {
        eprintln!("SKIP frame cost table: set TESSERA_COST=1 to run it");
        return;
    }
    let Some(gpu) = gpu_or_skip("frame cost") else { return };
    eprintln!("frame cost: bind queue family {:?}", gpu.bind_family);
    eprintln!("columns: map+unmap calls / ensure+flush calls / frame start until the draw may run, ms, three runs each; last: an empty synchronised submission, included in the third column");
    for c in configs() {
        for (burst, touch) in [(false, 64), (true, 64), (true, 512), (true, 4096)] {
            let mut runs = Vec::new();
            for _ in 0..3 {
                let Some(r) = frame(&gpu, &c, burst, touch) else { return };
                runs.push(r);
            }
            let f = |i: usize| runs.iter().map(|r| match i { 0 => r.0, 1 => r.1, 2 => r.2, _ => r.3 }).map(|v| format!("{v:.2}")).collect::<Vec<_>>().join(" / ");
            eprintln!("{:48} {:16} touch {:4}: {:>22} | {:>22} | {:>26} | empty submit {}", c.name, if burst { "burst 4736 maps" } else { "ordinary 54+58" }, touch, f(0), f(1), f(2), f(3));
        }
    }
}

// ---- 10 GiB, lazy ------------------------------------------------------------------------------------

fn mem_available_kib() -> u64 {
    let s = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    s.lines().find_map(|l| l.strip_prefix("MemAvailable:")).and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok()).unwrap_or(0)
}

/// 10 GiB of class S mapped in lazy mode (no bind at map time), then frames whose draws read N scattered
/// pages: the first frame that touches them binds them, a second frame with the same pages binds nothing.
/// Set `TESSERA_BIG=1`; `TESSERA_BIG_GIB` changes the size.
#[test]
fn ten_gib_mapped_lazily_then_frames_touching_n_pages() {
    if std::env::var("TESSERA_BIG").as_deref() != Ok("1") {
        eprintln!("SKIP lazy big pool: set TESSERA_BIG=1 to run it");
        return;
    }
    let gib: u64 = std::env::var("TESSERA_BIG_GIB").ok().and_then(|s| s.parse().ok()).unwrap_or(10);
    let bytes = gib << 30;
    if mem_available_kib() * 1024 < bytes + (4 << 30) {
        eprintln!("SKIP lazy big pool: MemAvailable is less than the pool plus 4 GiB");
        return;
    }
    let Some(gpu) = gpu_or_skip("lazy big") else { return };
    let pages = (bytes / PAGE_SIZE) as usize;
    for (name, opts, no_res) in [("recommended", MirrorOptions::recommended(), false), ("recommended, no residency", MirrorOptions::recommended(), true), ("default options (eager)", MirrorOptions::default(), false)] {
        let area = Area::new(pages);
        let mut c = PoolConfig { s_bytes: bytes, mirror_base: area.addr(0), mirror_span: area.len as u64, ..Default::default() };
        c.mirror_no_residency = no_res;
        let Ok(pool) = Pool::with_gpu_options(gpu.clone(), &c, &opts) else { return };
        let ppc = pool.pages_per_chunk(PageClass::S);
        let mut order = alloc_all(&pool, PageClass::S, pages as u32, ppc);
        shuffle(&mut order, 42);
        let t = Instant::now();
        // SAFETY: the area belongs to this test.
        unsafe { pool.map_pages(PageClass::S, &order, area.slot(0)).unwrap() };
        eprintln!("lazy big [{name}]: map {pages} shuffled pages: {:.0} ms, {} binds pending", ms(t), pool.pending_binds());
        if !opts.lazy {
            let t = Instant::now();
            let info = pool.flush_binds_blocking().unwrap();
            eprintln!("lazy big [{name}]: eager flush of {} pages as {} binds: {:.0} ms", info.pending, info.binds, ms(t));
        }
        for n in [64usize, 512, 4096] {
            let mut cold = [0.0; 3];
            let mut warm = [0.0; 3];
            let mut binds = 0u64;
            for run in 0..3 {
                // n distinct slots chosen by a generator (shuffling all slots and truncating would keep
                // the front of the list nearly unchanged).
                let mut seen = std::collections::BTreeSet::new();
                let mut x = 0x2545_f491_4f6c_dd1d_u64 ^ ((n * 10 + run) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                while seen.len() < n {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    seen.insert((x % pages as u64) as usize);
                }
                let mut slots: Vec<usize> = seen.into_iter().collect();
                shuffle(&mut slots, 5);
                let ranges: Vec<(u64, u64)> = slots.iter().map(|&s| (area.addr(s), 8)).collect();
                for pass in 0..2 {
                    let before = pool.mirror_stats().ensured_pages;
                    let t = Instant::now();
                    pool.ensure_bound_ranges(&ranges).unwrap();
                    pool.flush_binds().unwrap();
                    pool.submit_synced(|_, _| {}).unwrap();
                    let v = ms(t);
                    if pass == 0 {
                        cold[run] = v;
                        binds = pool.mirror_stats().ensured_pages - before;
                    } else {
                        warm[run] = v;
                    }
                }
                // Data check on this frame's pages.
                for &s in &slots {
                    area.words(s)[0] = pattern(s, run);
                }
                slots.sort();
                let w = first_words(&pool, &area, &slots);
                assert!(slots.iter().zip(&w).all(|(&s, &x)| x == pattern(s, run)), "[{name}] n {n}: GPU read wrong data");
            }
            eprintln!("lazy big [{name}]: draws touching {n:4} pages: first touch {} ms ({binds} binds queued), same pages again {} ms", three(cold), three(warm));
        }
        // SAFETY: as above.
        unsafe { pool.unmap(area.slot(0), pages as u32, Restore::NoAccess).unwrap() };
    }
}
