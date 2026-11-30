//! Question 3: two ways of putting driver memory at addresses chosen by the caller.
//!  (a) export fd (dma-buf) + mmap MAP_FIXED per 64 KiB piece;
//!  (b) VK_EXT_map_memory_placed through VK_KHR_map_memory2.
//! run(base, span) assumes [base, base+span) is address space the caller owns (VirtualAlloc'ed, committed, in
//! Wine; plain anonymous mmap natively). Every test starts at `base` and restores plain anonymous memory after.
use ash::{khr, vk, Entry};
use std::ffi::{c_void, CStr};
use std::time::Instant;

const PIECE: usize = 64 << 10;

struct Ctx {
    instance: ash::Instance,
    dev: ash::Device,
    phys: vk::PhysicalDevice,
    map2: khr::map_memory2::Device,
    fd_fn: khr::external_memory_fd::Device,
    ty_d: u32,
    ty_e: u32,
}

fn mmap_fixed_anon(at: usize, len: usize) {
    let r = unsafe {
        libc::mmap(at as *mut c_void, len, libc::PROT_READ | libc::PROT_WRITE,
                   libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED, -1, 0)
    };
    assert!(r != libc::MAP_FAILED, "restore failed");
}

fn vma_count() -> usize {
    std::fs::read_to_string("/proc/self/maps").map(|s| s.lines().count()).unwrap_or(0)
}

fn shuffled(n: usize) -> Vec<usize> {
    let mut off: Vec<usize> = (0..n).collect();
    let mut seed = 0x9e3779b97f4a7c15u64;
    for i in (1..n).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        off.swap(i, ((seed >> 33) as usize) % (i + 1));
    }
    off
}

unsafe fn setup() -> Result<Ctx, String> {
    let entry = Entry::load().map_err(|e| format!("Entry::load: {e}"))?;
    let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
    let instance = entry
        .create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None)
        .map_err(|e| format!("create_instance: {e:?}"))?;
    let phys = instance.enumerate_physical_devices().map_err(|e| format!("{e:?}"))?[0];
    let props = instance.get_physical_device_properties(phys);
    println!("device: {} (api {}.{}.{})", CStr::from_ptr(props.device_name.as_ptr()).to_string_lossy(),
        vk::api_version_major(props.api_version), vk::api_version_minor(props.api_version), vk::api_version_patch(props.api_version));
    let mut placed_f = vk::PhysicalDeviceMapMemoryPlacedFeaturesEXT::default();
    let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut placed_f);
    instance.get_physical_device_features2(phys, &mut f2);
    println!("features: memoryMapPlaced={} memoryMapRangePlaced={} memoryUnmapReserve={}",
        placed_f.memory_map_placed, placed_f.memory_map_range_placed, placed_f.memory_unmap_reserve);
    let mut placed_p = vk::PhysicalDeviceMapMemoryPlacedPropertiesEXT::default();
    let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut placed_p);
    instance.get_physical_device_properties2(phys, &mut p2);
    println!("properties: minPlacedMemoryMapAlignment={:#x}", placed_p.min_placed_memory_map_alignment);
    let mp = instance.get_physical_device_memory_properties(phys);
    let find = |want: vk::MemoryPropertyFlags, not: vk::MemoryPropertyFlags| {
        (0..mp.memory_type_count).find(|&i| {
            let f = mp.memory_types[i as usize].property_flags;
            f.contains(want) && !f.intersects(not)
        })
    };
    let ty_d = find(vk::MemoryPropertyFlags::DEVICE_LOCAL | vk::MemoryPropertyFlags::HOST_VISIBLE, vk::MemoryPropertyFlags::empty())
        .ok_or("no D type")?;
    let ty_e = find(vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_CACHED, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .ok_or("no E type")?;
    println!("memory types: D (device-local+host-visible) = {ty_d}, E (host-visible+cached, system) = {ty_e}");
    let exts = [c"VK_KHR_external_memory_fd".as_ptr(), c"VK_EXT_external_memory_dma_buf".as_ptr(),
        c"VK_KHR_external_memory".as_ptr(), c"VK_KHR_map_memory2".as_ptr(), c"VK_EXT_map_memory_placed".as_ptr()];
    let prio = [1.0f32];
    let q = [vk::DeviceQueueCreateInfo::default().queue_family_index(0).queue_priorities(&prio)];
    let mut en_placed = vk::PhysicalDeviceMapMemoryPlacedFeaturesEXT::default()
        .memory_map_placed(true).memory_unmap_reserve(true);
    let dci = vk::DeviceCreateInfo::default().queue_create_infos(&q).enabled_extension_names(&exts).push_next(&mut en_placed);
    let dev = instance.create_device(phys, &dci, None).map_err(|e| format!("create_device: {e:?}"))?;
    let map2 = khr::map_memory2::Device::new(&instance, &dev);
    let fd_fn = khr::external_memory_fd::Device::new(&instance, &dev);
    Ok(Ctx { instance, dev, phys, map2, fd_fn, ty_d, ty_e })
}

impl Ctx {
    unsafe fn alloc(&self, size: usize, ty: u32, export_dmabuf: bool) -> Result<vk::DeviceMemory, vk::Result> {
        let mut exp = vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut ai = vk::MemoryAllocateInfo::default().allocation_size(size as u64).memory_type_index(ty);
        if export_dmabuf { ai = ai.push_next(&mut exp); }
        self.dev.allocate_memory(&ai, None)
    }
    unsafe fn map_placed(&self, mem: vk::DeviceMemory, off: u64, size: u64, at: usize) -> Result<*mut c_void, vk::Result> {
        let mut placed = vk::MemoryMapPlacedInfoEXT { p_placed_address: at as *mut c_void, ..Default::default() };
        let info = vk::MemoryMapInfoKHR::default().memory(mem).offset(off).size(size)
            .flags(vk::MemoryMapFlags::PLACED_EXT).push_next(&mut placed);
        let mut out = std::ptr::null_mut();
        let r = (self.map2.fp().map_memory2_khr)(self.dev.handle(), &info, &mut out);
        if r == vk::Result::SUCCESS { Ok(out) } else { Err(r) }
    }
    unsafe fn map_plain(&self, mem: vk::DeviceMemory, off: u64, size: u64) -> Result<*mut c_void, vk::Result> {
        let info = vk::MemoryMapInfoKHR::default().memory(mem).offset(off).size(size);
        let mut out = std::ptr::null_mut();
        let r = (self.map2.fp().map_memory2_khr)(self.dev.handle(), &info, &mut out);
        if r == vk::Result::SUCCESS { Ok(out) } else { Err(r) }
    }
    unsafe fn unmap(&self, mem: vk::DeviceMemory, reserve: bool) -> vk::Result {
        let mut info = vk::MemoryUnmapInfoKHR::default().memory(mem);
        if reserve { info.flags = vk::MemoryUnmapFlagsKHR::RESERVE_EXT; }
        (self.map2.fp().unmap_memory2_khr)(self.dev.handle(), &info)
    }
}

fn reserved(at: usize) -> &'static str {
    // MAP_FIXED_NOREPLACE fails with EEXIST when something is mapped there.
    unsafe {
        let r = libc::mmap(at as *mut c_void, PIECE, libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE, -1, 0);
        if r == libc::MAP_FAILED { "something is mapped there (EEXIST)" } else {
            libc::munmap(r, PIECE);
            "address range is FREE (nothing mapped)"
        }
    }
}

// (a): fd + mmap MAP_FIXED per 64 KiB piece, plus a second mapping of piece 0.
unsafe fn test_a(c: &Ctx, base: usize, name: &str, ty: u32, mib: usize) {
    let pieces = (mib << 20) / PIECE;
    let t = Instant::now();
    let mem = match c.alloc(mib << 20, ty, true) { Ok(m) => m, Err(e) => { println!("(a) {name}: allocate failed {e:?}"); return; } };
    let t_alloc = t.elapsed();
    let fd = match c.fd_fn.get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(mem)
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)) { Ok(f) => f, Err(e) => { println!("(a) {name}: get_memory_fd failed {e:?}"); return; } };
    let off = shuffled(pieces);
    let t = Instant::now();
    let mut failed = 0;
    let mut maps: Vec<(usize, usize)> = (0..pieces).map(|i| (i, off[i])).collect();
    maps.push((pieces, off[0]));
    for &(slot, piece) in &maps {
        let r = libc::mmap((base + slot * PIECE) as *mut c_void, PIECE, libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_FIXED, fd, (piece * PIECE) as i64);
        if r == libc::MAP_FAILED { failed += 1; }
    }
    let t_map = t.elapsed();
    // Check through the driver's own mapping of the same allocation.
    let own = c.map_plain(mem, 0, vk::WHOLE_SIZE).unwrap() as *mut u8;
    let mut wrong = 0;
    for slot in 0..pieces { *((base + slot * PIECE) as *mut u64) = slot as u64 ^ 0x5a5a; }
    for slot in 0..pieces { if *(own.add(off[slot] * PIECE) as *const u64) != slot as u64 ^ 0x5a5a { wrong += 1; } }
    let alias_ok = *((base + pieces * PIECE) as *const u64) == 0x5a5a; // slot `pieces` = piece of slot 0 (value slot0^0x5a5a = 0x5a5a)
    println!("(a) {name}: {mib} MiB = {pieces} pieces (+1 alias): allocate {:?}, {} mmaps failed, {:.2} us per mmap, \
driver-pointer cross-check wrong={wrong}, second mapping of piece 0 sees the write: {alias_ok}, VMAs now {}",
        t_alloc, failed, t_map.as_secs_f64() * 1e6 / maps.len() as f64, vma_count());
    mmap_fixed_anon(base, (pieces + 1) * PIECE);
    c.unmap(mem, false);
    libc::close(fd);
    c.dev.free_memory(mem, None);
}

// (b) placed: the cases.
unsafe fn test_b(c: &Ctx, base: usize, name: &str, ty: u32, mib: usize) {
    println!("(b) {name}:");
    let size = mib << 20;
    let mem = match c.alloc(size, ty, false) { Ok(m) => m, Err(e) => { println!("  allocate failed {e:?}"); return; } };
    // b1: whole allocation at base.
    let t = Instant::now();
    let r = c.map_placed(mem, 0, vk::WHOLE_SIZE, base);
    let dt = t.elapsed();
    match r {
        Ok(p) => {
            *(base as *mut u64) = 0x1234; *((base + size - 8) as *mut u64) = 0x5678; *((base + PIECE) as *mut u64) = 0xBEEF;
            println!("  b1 whole allocation ({mib} MiB) placed at {base:#x}: ok in {:?}, returned {:p} (same: {}), writable: {}",
                dt, p, p as usize == base, *(base as *const u64) == 0x1234);
        }
        Err(e) => println!("  b1 whole allocation placed: FAILED {e:?}"),
    }
    // b4: same allocation mapped a second time (placed, other address) while still mapped.
    let r2 = c.map_placed(mem, 0, vk::WHOLE_SIZE, base + size);
    println!("  b2 (invalid use: the memory is already mapped) second placed map at base+{mib} MiB: {:?}; word at base {:#x}, word at the second address {:#x}",
        r2.map(|p| p as usize - base), *(base as *const u64), *((base + size) as *const u64));
    *((base + size) as *mut u64) = 0x9999;
    println!("     after writing 0x9999 through the second address, the first address reads {:#x}", *(base as *const u64));
    println!("  b3 plain map of the same allocation while mapped: returned base+{:?}", c.map_plain(mem, 0, vk::WHOLE_SIZE).map(|p| p as usize - base));
    // unmap with and without reserve
    let r = c.unmap(mem, true);
    println!("  b4 unmap with RESERVE_EXT: {r:?}; afterwards: {}", reserved(base));
    // b5: sub-range placed at a scattered address
    let r = c.map_placed(mem, PIECE as u64, PIECE as u64, base + 7 * PIECE);
    println!("  b5 (invalid use: memoryMapRangePlaced=false) sub-range (offset 64 KiB, size 64 KiB) placed at base+448 KiB: returned pointer = base+{:?}; word at returned pointer {:#x} (0xBEEF = true offset 64 KiB), word at the placed address {:#x}",
        r.map(|p| p as usize - base), if let Ok(p) = r { *(p as *const u64) } else { 0 }, *((base + 7 * PIECE) as *const u64));
    if r.is_ok() { c.unmap(mem, true); }
    let r = c.map_placed(mem, 0, PIECE as u64, base);
    println!("  b6 (invalid use) sub-range (offset 0, size 64 KiB, smaller than the allocation) placed at base: returned base+{:?}", r.map(|p| p as usize - base));
    if r.is_ok() { c.unmap(mem, true); }
    // b7: whole map again after a reserving unmap: data still there?
    let r = c.map_placed(mem, 0, vk::WHOLE_SIZE, base);
    println!("  b7 placed again at the same address after unmap: {:?}; first word still {:#x}",
        r.map(|p| p as usize), *(base as *const u64));
    c.unmap(mem, false);
    println!("  b8 after unmap WITHOUT reserve: {}", reserved(base));
    mmap_fixed_anon(base, size + size);
    c.dev.free_memory(mem, None);
}

// (b) placed: many separate 64 KiB allocations, each placed at a scattered slot.
unsafe fn test_b_many(c: &Ctx, base: usize, name: &str, ty: u32, n: usize) {
    let slots = shuffled(n);
    let t = Instant::now();
    let mut mems = Vec::with_capacity(n);
    let mut alloc_fail = None;
    for _ in 0..n {
        match c.alloc(PIECE, ty, false) { Ok(m) => mems.push(m), Err(e) => { alloc_fail = Some((mems.len(), e)); break; } }
    }
    let t_alloc = t.elapsed();
    let t = Instant::now();
    let mut map_fail = None;
    let mut mapped = 0;
    for (i, &m) in mems.iter().enumerate() {
        match c.map_placed(m, 0, vk::WHOLE_SIZE, base + slots[i] * PIECE) {
            Ok(_) => mapped += 1,
            Err(e) => { map_fail = Some((i, e)); break; }
        }
    }
    let t_map = t.elapsed();
    let mut wrong = 0;
    for i in 0..mapped { let p = (base + slots[i] * PIECE) as *mut u64; *p = i as u64; }
    for i in 0..mapped { if *((base + slots[i] * PIECE) as *const u64) != i as u64 { wrong += 1; } }
    let vmas = vma_count();
    let t = Instant::now();
    for i in 0..mapped { c.unmap(mems[i], true); }
    let t_unmap = t.elapsed();
    let t = Instant::now();
    for &m in &mems { c.dev.free_memory(m, None); }
    let t_free = t.elapsed();
    let k = mems.len().max(1) as f64;
    println!("(b) {name}: {n} separate 64 KiB allocations placed at shuffled slots: allocated {} (fail {:?}) {:.2} us each; \
mapped {mapped} (fail {:?}) {:.2} us each; data wrong={wrong}; VMAs while mapped {vmas}; unmap(reserve) {:.2} us each; free {:.2} us each",
        mems.len(), alloc_fail, t_alloc.as_secs_f64() * 1e6 / k, map_fail, t_map.as_secs_f64() * 1e6 / (mapped.max(1)) as f64,
        t_unmap.as_secs_f64() * 1e6 / (mapped.max(1)) as f64, t_free.as_secs_f64() * 1e6 / k);
    mmap_fixed_anon(base, n * PIECE);
}

pub fn run(base: usize, span: usize) {
    unsafe {
        println!("area {base:#x} + {} MiB", span >> 20);
        let c = match setup() { Ok(c) => c, Err(e) => { println!("setup failed: {e}"); return; } };
        let _ = &c.phys; let _ = &c.instance;
        test_a(&c, base, "D (device-local+host-visible)", c.ty_d, 64);
        test_a(&c, base, "E (system, cached)", c.ty_e, 64);
        test_b(&c, base, "D (device-local+host-visible)", c.ty_d, 64);
        test_b(&c, base, "E (system, cached)", c.ty_e, 64);
        test_b_many(&c, base, "E", c.ty_e, 4096);
        test_b_many(&c, base, "D", c.ty_d, 4096);
        test_b_many(&c, base, "E", c.ty_e, 16384);
        println!("done");
    }
}

#[repr(C)]
pub struct RunArgs { base: u64, span: u64 }
extern "C" fn run_entry(p: *mut c_void) -> u32 {
    let a = unsafe { &*(p as *const RunArgs) };
    run(a.base as usize, a.span as usize);
    0
}
#[no_mangle]
#[used]
pub static __wine_unix_call_funcs: [extern "C" fn(*mut c_void) -> u32; 1] = [run_entry];
