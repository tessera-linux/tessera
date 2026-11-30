//! Step 1 of the shared title memory plan (docs/research/15-m4-plan.md, docs/research/31-shared-memory-step1.md):
//! the reservation and sparse binding semantics the live title will lean on, checked in isolation.
//!
//! Every test here creates a Vulkan device and so is `#[ignore]`d. Run them one at a time, after
//! `pgrep -af title-m` shows no game, and check the kernel log after each:
//!
//! ```text
//! cargo test -p tessera-pool --test shared_memory -- --ignored --exact --nocapture <test name>
//! journalctl -k -b --no-pager | grep -cE 'amdgpu.*(page fault|timeout|reset)'   # must print 0
//! ```
//!
//! Each test panics (it does not skip) when Vulkan or sparse binding is missing, because an ignored test is
//! run on purpose.

mod common;
use common::*;
use std::sync::Arc;
use tessera_pool::extents::{Extents, State};
use tessera_pool::*;

fn gpu() -> Arc<Gpu> {
    let g = Gpu::new().expect("a Vulkan device");
    assert!(g.sparse, "{}: no sparse binding", g.device_name);
    eprintln!("device {}; bufferDeviceAddress {}", g.device_name, g.buffer_device_address);
    g
}

fn plain_pool(gpu: &Arc<Gpu>, pages: u64) -> Pool {
    Pool::with_gpu(gpu.clone(), &PoolConfig { s_bytes: pages * PAGE_SIZE, chunk_bytes: MIB, ..Default::default() }).expect("pool")
}

fn mirror_pool(gpu: &Arc<Gpu>, area: &Area, pages: u64) -> Pool {
    let cfg = PoolConfig { s_bytes: pages * PAGE_SIZE, chunk_bytes: MIB, mirror_base: area.addr(0), mirror_span: area.len as u64, ..Default::default() };
    let pool = Pool::with_gpu_options(gpu.clone(), &cfg, &MirrorOptions::default()).expect("pool");
    assert_eq!(pool.mirror_fallback(), None, "the driver did not offer a shareable sparse mirror");
    assert!(pool.mirror_range().is_some());
    pool
}

/// The permission string ("rw-s", "---p") of the mapping that holds `addr`, from /proc/self/maps.
fn perms(addr: u64) -> String {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    for line in maps.lines() {
        let mut it = line.split_whitespace();
        let range = it.next().unwrap();
        let perm = it.next().unwrap();
        let (a, b) = range.split_once('-').unwrap();
        let (a, b) = (u64::from_str_radix(a, 16).unwrap(), u64::from_str_radix(b, 16).unwrap());
        if (a..b).contains(&addr) {
            return perm.to_string();
        }
    }
    "unmapped".to_string()
}

/// Copies the first word of each of `slots` out of the mirror (after binding and waiting for the binds).
fn gpu_words(pool: &Pool, area: &Area, slots: &[usize]) -> Vec<u64> {
    let mut host = HostBuffer::new(pool.gpu(), slots.len() * 8).unwrap();
    host.bytes_mut().fill(0xee);
    let (buf, base) = pool.gpu_view(area.addr(0), 8).unwrap();
    pool.submit_synced(|dev, cb| {
        let regions: Vec<vk::BufferCopy> = slots.iter().enumerate().map(|(i, &s)| vk::BufferCopy { src_offset: base + (s * PAGE_U) as u64, dst_offset: i as u64 * 8, size: 8 }).collect();
        // SAFETY: both buffers are live and the regions lie inside them; the command buffer is recording.
        unsafe { dev.cmd_copy_buffer(cb, buf, host.buffer, &regions) };
    })
    .unwrap();
    le_words(host.bytes())
}

/// Writes `value` into the first word of `slot` through the mirror, with the GPU.
fn gpu_write(pool: &Pool, area: &Area, slot: usize, value: u64) {
    let mut host = HostBuffer::new(pool.gpu(), 8).unwrap();
    host.bytes_mut().copy_from_slice(&value.to_le_bytes());
    let (buf, base) = pool.gpu_view(area.addr(slot), 8).unwrap();
    pool.submit_synced(|dev, cb| {
        let r = [vk::BufferCopy { src_offset: 0, dst_offset: base, size: 8 }];
        // SAFETY: both buffers are live and the region lies inside them; the command buffer is recording.
        unsafe { dev.cmd_copy_buffer(cb, host.buffer, buf, &r) };
    })
    .unwrap();
}

/// Declarations. Prints what the driver says for the chunk buffers and the sparse mirror, builds a mirror pool
/// and asks the mirror's device address.
///
/// Run: `cargo test -p tessera-pool --test shared_memory -- --ignored --exact --nocapture declarations_are_accepted_and_the_mirror_has_an_address`
/// Should print: both configurations with `exportable: true, dedicated_only: false`, `mirror device address 0x...`
/// and `test ... ok`. If the sparse line says `exportable: false` or `dedicated_only: true`, the pool is made
/// without a mirror and the test fails at the first assertion: that is the fallback case, and a finding.
#[test]
#[ignore = "creates a Vulkan device"]
fn declarations_are_accepted_and_the_mirror_has_an_address() {
    let gpu = gpu();
    let usage = tessera_pool::buffer_usage(&gpu);
    let plain = gpu.external_buffer_support(vk::BufferCreateFlags::empty(), usage);
    let sparse_flags = vk::BufferCreateFlags::SPARSE_BINDING | vk::BufferCreateFlags::SPARSE_ALIASED | vk::BufferCreateFlags::SPARSE_RESIDENCY;
    let sparse = gpu.external_buffer_support(sparse_flags, usage);
    eprintln!("chunk buffer  (usage {:#x}): {plain:?}", usage.as_raw());
    eprintln!("sparse mirror (usage {:#x}): {sparse:?}", usage.as_raw());
    assert!(plain.exportable);
    let area = Area::new(64);
    let pool = mirror_pool(&gpu, &area, 32);
    assert!(gpu.buffer_device_address, "the pool's own device enables bufferDeviceAddress when the driver has it");
    let (buf, _) = pool.gpu_view(area.addr(0), PAGE_SIZE).unwrap();
    // SAFETY: the buffer is live and was created with SHADER_DEVICE_ADDRESS usage.
    let address = unsafe { gpu.device.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buf)) };
    eprintln!("mirror device address {address:#x}");
    assert_ne!(address, 0);
}

/// Reserve only, reserve and commit, decommit.
///
/// Run: `cargo test -p tessera-pool --test shared_memory -- --ignored --exact --nocapture reserve_commit_decommit_follow_the_restore_mode`
/// Should print the permission strings it checks; `---p` while only reserved, `rw-s` while a pool page is
/// shown, `---p` after `NoAccess`, `rw-p` after `ReadWrite`, and `Forget` leaves the (anonymous) memory that
/// replaced the view untouched.
#[test]
#[ignore = "creates a Vulkan device"]
fn reserve_commit_decommit_follow_the_restore_mode() {
    let gpu = gpu();
    let area = Area::new(8);
    let pool = plain_pool(&gpu, 8);
    let run = pool.alloc_pages(PageClass::S, 4).unwrap();
    // Reserve only: no access, nothing shown.
    assert_eq!(perms(area.addr(0)), "---p");
    assert!(pool.page_at(area.addr(0)).is_none());
    // A page shown in reserve-only address space.
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_run(run, area.slot(0)).unwrap() };
    assert_eq!(perms(area.addr(0)), "rw-s");
    area.words(0)[0] = 0x1111;
    area.words(3)[0] = 0x4444;
    // Reserve only again: the address space stays reserved, the pool forgets the pages.
    // SAFETY: as above.
    assert_eq!(unsafe { pool.unmap(area.slot(0), 2, Restore::NoAccess).unwrap() }, 2);
    assert_eq!(perms(area.addr(0)), "---p", "reserve only after unmap");
    assert_eq!(perms(area.addr(2)), "rw-s", "slots 2 and 3 still show pages");
    // Commit: private read-write memory, zero filled.
    // SAFETY: as above.
    assert_eq!(unsafe { pool.unmap(area.slot(2), 2, Restore::ReadWrite).unwrap() }, 2);
    assert_eq!(perms(area.addr(2)), "rw-p", "committed after unmap");
    assert_eq!(area.words(2)[0], 0);
    assert_eq!(area.words(3)[0], 0, "the page's bytes are not in the committed memory");
    // The page is still the pool's: shown again, its bytes are back.
    // SAFETY: as above.
    unsafe { pool.map_pages(PageClass::S, &[PageIndex(run.first.0 + 3)], area.slot(5)).unwrap() };
    assert_eq!(area.words(5)[0], 0x4444);
    // Decommit by Wine: Wine puts its own anonymous memory over the view, then the pool forgets without touching
    // the address space.
    // SAFETY: the slot belongs to this test.
    let r = unsafe { libc::mmap(area.slot(5).cast(), PAGE_U, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED, -1, 0) };
    assert_ne!(r, libc::MAP_FAILED);
    area.words(5)[0] = 0x5555;
    // SAFETY: with `Forget` the address space is not touched.
    assert_eq!(unsafe { pool.unmap(area.slot(5), 1, Restore::Forget).unwrap() }, 1);
    assert_eq!(area.words(5)[0], 0x5555, "Forget does not overwrite what Wine put there");
    assert!(pool.page_at(area.addr(5)).is_none());
    pool.free_pages(run).expect("every page is unmapped, so the run can be freed");
}

/// Release with size 0 through recorded extents.
///
/// Run: `cargo test -p tessera-pool --test shared_memory -- --ignored --exact --nocapture release_size_zero_forgets_the_whole_recorded_extent`
/// Should end with `test ... ok`: after the release the pool shows no slots and the pages can be freed.
#[test]
#[ignore = "creates a Vulkan device"]
fn release_size_zero_forgets_the_whole_recorded_extent() {
    let gpu = gpu();
    let area = Area::new(16);
    let pool = plain_pool(&gpu, 16);
    let run = pool.alloc_pages(PageClass::S, 8).unwrap();
    let mut ext = Extents::new();
    ext.reserve(area.addr(0), area.len as u64, State::Placeholder).unwrap();
    for (slot, page) in [(0usize, 0u32), (1, 1), (6, 2), (7, 3), (12, 4)] {
        ext.show(area.addr(slot), PAGE_SIZE).unwrap();
        // SAFETY: the area belongs to this test.
        unsafe { pool.map_pages(PageClass::S, &[PageIndex(run.first.0 + page)], area.slot(slot)).unwrap() };
    }
    assert_eq!(pool.mapped_slots(), 5);
    // The title's release names no size; the record gives the extent and the shown stretches.
    let views = ext.release(area.addr(0), 0).unwrap();
    assert_eq!(views.len(), 3, "slots 0-1, 6-7 and 12");
    for (at, len) in views {
        // The system frees the range itself; the pool only forgets.
        // SAFETY: `Forget` touches no address space.
        unsafe { pool.unmap(at as *mut u8, (len / PAGE_SIZE) as u32, Restore::Forget).unwrap() };
    }
    assert_eq!(pool.mapped_slots(), 0);
    pool.free_pages(run).expect("the pages are free to reuse");
}

/// Placeholder split and replace as the HLE's xmem does it.
///
/// Run: `cargo test -p tessera-pool --test shared_memory -- --ignored --exact --nocapture placeholder_split_and_replace_follow_the_hle_order`
/// Should end with `test ... ok`: a view cut out of a placeholder shows its page, is unmapped back to a placeholder
/// and shows another page; a neighbour view is untouched.
#[test]
#[ignore = "creates a Vulkan device"]
fn placeholder_split_and_replace_follow_the_hle_order() {
    let gpu = gpu();
    let area = Area::new(16);
    let pool = plain_pool(&gpu, 8);
    let run = pool.alloc_pages(PageClass::S, 4).unwrap();
    let mut ext = Extents::new();
    ext.reserve(area.addr(0), area.len as u64, State::Placeholder).unwrap();
    let page = |i: u32| PageIndex(run.first.0 + i);
    // `show` of xmem: split the range out of the placeholder, replace it by a view.
    for (slot, p) in [(2usize, 0u32), (3, 1)] {
        ext.split(area.addr(slot), PAGE_SIZE).unwrap();
        ext.show(area.addr(slot), PAGE_SIZE).unwrap();
        // SAFETY: the area belongs to this test.
        unsafe { pool.map_pages(PageClass::S, &[page(p)], area.slot(slot)).unwrap() };
        area.words(slot)[0] = 0xa0 + p as u64;
    }
    // `unmap` of xmem over slot 2: the view is returned to a placeholder (pool: back to no access).
    let back = ext.unshow(area.addr(2), PAGE_SIZE).unwrap();
    assert_eq!(back, vec![(area.addr(2), PAGE_SIZE)]);
    // SAFETY: as above.
    unsafe { pool.unmap(area.slot(2), 1, Restore::NoAccess).unwrap() };
    assert_eq!(perms(area.addr(2)), "---p");
    // A split of a slot that is a view is refused (the HLE ignores that failure when the range is whole).
    assert!(ext.split(area.addr(3), PAGE_SIZE / 2).is_err());
    // Replace it by another page.
    ext.show(area.addr(2), PAGE_SIZE).unwrap();
    // SAFETY: as above.
    unsafe { pool.map_pages(PageClass::S, &[page(2)], area.slot(2)).unwrap() };
    area.words(2)[0] = 0xa2;
    assert_eq!(area.words(3)[0], 0xa1, "the neighbour view was not touched");
    assert_eq!(pool.page_at(area.addr(2)), Some((PageClass::S, page(2))));
    // Map the new page over a slot that still shows one: the pool replaces it (the HLE's `map` after `unmap`).
    // SAFETY: as above.
    unsafe { pool.map_pages(PageClass::S, &[page(0)], area.slot(3)).unwrap() };
    assert_eq!(pool.mappings_of(PageClass::S, page(1)), Vec::<u64>::new());
    assert_eq!(pool.mappings_of(PageClass::S, page(0)), vec![area.addr(3)]);
}

/// Alias of one physical page at two addresses, seen by the CPU and by the GPU through the mirror.
///
/// Run: `cargo test -p tessera-pool --test shared_memory -- --ignored --exact --nocapture one_page_at_two_addresses_is_one_page`
/// Should end with `test ... ok`.
#[test]
#[ignore = "creates a Vulkan device"]
fn one_page_at_two_addresses_is_one_page() {
    let gpu = gpu();
    let area = Area::new(16);
    let pool = mirror_pool(&gpu, &area, 8);
    let run = pool.alloc_pages(PageClass::S, 2).unwrap();
    // SAFETY: the area belongs to this test.
    unsafe {
        pool.map_pages(PageClass::S, &[run.first], area.slot(1)).unwrap();
        pool.map_pages(PageClass::S, &[run.first], area.slot(9)).unwrap();
        pool.map_pages(PageClass::S, &[PageIndex(run.first.0 + 1)], area.slot(4)).unwrap();
    }
    area.words(1)[0] = 0xfeed;
    assert_eq!(area.words(9)[0], 0xfeed, "CPU: one write, two addresses");
    area.words(9)[1] = 0xbeef;
    assert_eq!(area.words(1)[1], 0xbeef);
    let mut at = pool.mappings_of(PageClass::S, run.first);
    at.sort();
    assert_eq!(at, vec![area.addr(1), area.addr(9)]);
    let words = gpu_words(&pool, &area, &[1, 9, 4]);
    assert_eq!(words[0], 0xfeed);
    assert_eq!(words[1], 0xfeed, "GPU: the same page behind the second address");
    assert_eq!(words[2], 0, "a different page is not affected");
    // GPU write through the alias, CPU read through the original.
    gpu_write(&pool, &area, 9, 0xcafe);
    assert_eq!(area.words(1)[0], 0xcafe, "GPU write through the alias is seen at the original address");
}

/// A CPU write seen by a GPU read, and a GPU write seen by the CPU, through scattered pages.
///
/// Run: `cargo test -p tessera-pool --test shared_memory -- --ignored --exact --nocapture cpu_write_gpu_read_and_back`
/// Should end with `test ... ok`.
#[test]
#[ignore = "creates a Vulkan device"]
fn cpu_write_gpu_read_and_back() {
    let gpu = gpu();
    const N: usize = 32;
    let area = Area::new(N + 4);
    let pool = mirror_pool(&gpu, &area, N as u64);
    let mut pages = alloc_all(&pool, PageClass::S, N as u32, 16);
    shuffle(&mut pages, 11);
    // SAFETY: the area belongs to this test.
    unsafe { pool.map_pages(PageClass::S, &pages, area.slot(0)).unwrap() };
    for round in 0..3u64 {
        for s in 0..N {
            area.words(s)[0] = pattern(s, round as usize);
        }
        let slots: Vec<usize> = (0..N).collect();
        let got = gpu_words(&pool, &area, &slots);
        for s in 0..N {
            assert_eq!(got[s], pattern(s, round as usize), "round {round}: GPU read of slot {s}");
        }
        for s in (0..N).step_by(3) {
            gpu_write(&pool, &area, s, !pattern(s, round as usize));
        }
        for s in (0..N).step_by(3) {
            assert_eq!(area.words(s)[0], !pattern(s, round as usize), "round {round}: CPU read of GPU write at slot {s}");
        }
    }
}

/// Re-binding a 64 KiB slot while an earlier submission that used it has retired (fence waited), and while it
/// has not.
///
/// Run: `cargo test -p tessera-pool --test shared_memory -- --ignored --exact --nocapture rebinding_a_slot_retired_and_in_flight`
/// Should print `retired: next read sees the new page` and then one line `in flight: N copies saw the page bound
/// before, M saw the page bound during, K saw neither` (N + M = 400, K = 0 on a correct driver). The retired case is asserted.
/// The in-flight case is NOT ordered by the pool (the bind waits on no submission semaphore): the line is what
/// was observed in this one run, not a guarantee. K above 0 would be a finding.
#[test]
#[ignore = "creates a Vulkan device"]
fn rebinding_a_slot_retired_and_in_flight() {
    let gpu = gpu();
    let area = Area::new(8);
    let pool = mirror_pool(&gpu, &area, 4);
    let run = pool.alloc_pages(PageClass::S, 2).unwrap();
    let (old, new) = (run.first, PageIndex(run.first.0 + 1));
    // SAFETY: the area belongs to this test.
    unsafe {
        pool.map_pages(PageClass::S, &[old], area.slot(0)).unwrap();
        pool.map_pages(PageClass::S, &[new], area.slot(7)).unwrap();
    }
    area.words(0)[0] = 0x01d;
    area.words(7)[0] = 0x2e0;
    assert_eq!(gpu_words(&pool, &area, &[0, 7]), vec![0x01d, 0x2e0]);
    // Retired: the submission above has finished (submit_synced waits for its fence). Rebind slot 0 to the new page.
    // SAFETY: as above.
    unsafe { pool.map_pages(PageClass::S, &[new], area.slot(0)).unwrap() };
    assert_eq!(gpu_words(&pool, &area, &[0]), vec![0x2e0]);
    eprintln!("retired: next read sees the new page");

    // In flight: a submission that copies slot 0 four hundred times is sent and not waited for; the slot is rebound
    // to the old page and the bind is flushed before the fence is waited on.
    const COPIES: usize = 400;
    let mut host = HostBuffer::new(&gpu, COPIES * 8).unwrap();
    host.bytes_mut().fill(0xee);
    let (buf, base) = pool.gpu_view(area.addr(0), 8).unwrap();
    pool.flush_binds().unwrap();
    let wait: Vec<vk::Semaphore> = pool.take_bind_wait().into_iter().collect();
    let dev = &gpu.device;
    // SAFETY: every handle is made here and destroyed before the end of the block; the queue is used under its lock.
    unsafe {
        let cpool = dev.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(gpu.queue_family), None).unwrap();
        let cb = dev.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(cpool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1)).unwrap()[0];
        dev.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default()).unwrap();
        for i in 0..COPIES {
            dev.cmd_copy_buffer(cb, buf, host.buffer, &[vk::BufferCopy { src_offset: base, dst_offset: (i * 8) as u64, size: 8 }]);
        }
        dev.end_command_buffer(cb).unwrap();
        let fence = dev.create_fence(&vk::FenceCreateInfo::default(), None).unwrap();
        let cbs = [cb];
        let stages = vec![vk::PipelineStageFlags::ALL_COMMANDS; wait.len()];
        {
            let q = gpu.lock_queue();
            dev.queue_submit(*q, &[vk::SubmitInfo::default().command_buffers(&cbs).wait_semaphores(&wait).wait_dst_stage_mask(&stages)], fence).unwrap();
        }
        // The rebind: slot 0 shows the old page again; flushed without waiting for the submission.
        pool.map_pages(PageClass::S, &[old], area.slot(0)).unwrap();
        pool.flush_binds().unwrap();
        dev.wait_for_fences(&[fence], true, u64::MAX).unwrap();
        dev.destroy_fence(fence, None);
        dev.destroy_command_pool(cpool, None);
    }
    pool.recycle_bind_semaphores();
    let words = le_words(host.bytes());
    let saw_new = words.iter().filter(|&&w| w == 0x2e0).count();
    let saw_old = words.iter().filter(|&&w| w == 0x01d).count();
    eprintln!("in flight: {saw_new} copies saw the page bound before, {saw_old} saw the page bound during, {} saw neither", COPIES - saw_new - saw_old);
    // Once the submission has retired, the rebind is in effect.
    assert_eq!(gpu_words(&pool, &area, &[0]), vec![0x01d], "after retirement the slot shows the page it was rebound to");
}
