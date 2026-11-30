//! The Wine unix library (architecture sections 3 and 6.2).
//!
//! Wine loads this library into the title's process when the Windows side asks for it with
//! `NtQueryVirtualMemory(MemoryWineLoadUnixLibByName)`, then calls its entries through
//! `__wine_unix_call_dispatcher(handle, code, args)`. The entries are the functions of
//! [`__wine_unix_call_funcs`], numbered as in [`tessera_proto::native::entry`]; each takes one pointer
//! to a `#[repr(C)]` block from [`tessera_proto::native`] and returns a status.
//!
//! This is the method `experiments/rust-unixlib` measured. The pool entries keep one global state behind a
//! mutex (they are short). The live entries (ABI 3, `docs/research/21-live-link.md`) do not use it: they keep
//! an `Arc<Live>` behind a read-write lock that is held only to clone the `Arc`, so a `live_submit` that waits
//! for the renderer never blocks `live_wait`, `live_presented` or the pool entries.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, RwLock};
use tessera_pool::{HostBuffer, MapRequest, MirrorOptions, Pool, PoolConfig, PoolError, Restore, vk};
use tessera_proto::native::{self, status};
use tessera_proto::{PageClass, PageIndex};
use tessera_render::live::{Live, LiveConfig, OwnedBatch, TargetRequest};
use tessera_render::{RenderError, Renderer};

struct Native {
    // Declared first so it is dropped before the pool whose device it uses.
    renderer: Option<Renderer>,
    /// Shared with the live renderer when `pool_create` was called with `CREATE_SHARED_RENDERER_DEVICE`.
    pool: Option<Arc<Pool>>,
    /// The pool was made on the renderer's device (the one owner of `docs/research/31` section 3.1).
    shared: bool,
}

static STATE: Mutex<Option<Native>> = Mutex::new(None);

/// The live renderer, once `live_init` has made it.
static LIVE: RwLock<Option<Arc<Live>>> = RwLock::new(None);
/// A `live_init` is making the device.
static LIVE_STARTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

type EntryFn = extern "C" fn(*mut c_void) -> u32;

/// The table Wine looks up by name. Order is [`tessera_proto::native::entry`].
#[used]
#[unsafe(no_mangle)]
pub static __wine_unix_call_funcs: [EntryFn; native::entry::COUNT] =
    [
        init,
        pool_create,
        pool_map,
        pool_unmap,
        submit_batch,
        shutdown,
        pool_alloc,
        pool_free,
        pool_selftest,
        pool_protect,
        live_init,
        live_submit,
        live_wait,
        live_presented,
        live_target,
        pool_map_batch,
        pool_forget_ranges,
        pool_stats,
    ];

fn pool_status(e: &PoolError) -> u32 {
    eprintln!("tessera-native: {e}");
    match e {
        PoolError::NoVulkan(_) => status::NO_VULKAN,
        PoolError::OutOfPages { .. } | PoolError::NoSuchClass(_) => status::OUT_OF_PAGES,
        PoolError::Mmap { .. } => status::MAP_FAILED,
        PoolError::BadAddress(_)
        | PoolError::PageOutOfRange { .. }
        | PoolError::NotAllocated { .. }
        | PoolError::StillMapped { .. }
        | PoolError::Unmapped(_)
        | PoolError::EmptyRange => status::BAD_ARGUMENT,
        _ => status::FAILED,
    }
}

/// Runs `f` on the argument block `p` with the state locked; turns panics into [`status::FAILED`].
fn with_args<A>(p: *mut c_void, f: impl FnOnce(&mut A, &mut Option<Native>) -> u32) -> u32 {
    if p.is_null() || !(p as usize).is_multiple_of(std::mem::align_of::<A>()) {
        return status::BAD_ARGUMENT;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller of the entry passes a pointer to a block of type `A` that nothing else
        // touches during the call (the entry's contract in `tessera_proto::native`). Null and
        // alignment were checked above.
        let args = unsafe { &mut *p.cast::<A>() };
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        f(args, &mut st)
    }))
    .unwrap_or_else(|_| {
        eprintln!("tessera-native: panic inside an entry");
        status::FAILED
    })
}

fn class_of(v: u32) -> Option<PageClass> {
    PageClass::from_u32(v)
}

extern "C" fn init(p: *mut c_void) -> u32 {
    with_args::<native::InitArgs>(p, |a, st| {
        if a.abi_version != native::ABI_VERSION {
            a.library_abi_version = native::ABI_VERSION;
            return status::BAD_ABI;
        }
        a.library_abi_version = native::ABI_VERSION;
        a.pid = std::process::id();
        st.get_or_insert(Native { renderer: None, pool: None, shared: false });
        status::OK
    })
}

extern "C" fn pool_create(p: *mut c_void) -> u32 {
    with_args::<native::PoolCreateArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        if n.pool.is_some() {
            return status::POOL_STATE;
        }
        let known = native::CREATE_NO_RESIDENCY | native::CREATE_SHARED_RENDERER_DEVICE | native::CREATE_SURFACE;
        let shared = a.flags & native::CREATE_SHARED_RENDERER_DEVICE != 0;
        if a.reserved != 0 || a.flags & !known != 0 || (a.flags & native::CREATE_SURFACE != 0 && !shared) {
            return status::BAD_ARGUMENT;
        }
        let config = PoolConfig {
            s_bytes: a.s_bytes,
            v_bytes: a.v_bytes,
            chunk_bytes: a.chunk_bytes,
            mirror_base: a.mirror_base,
            mirror_span: a.mirror_span,
            mirror_no_residency: a.flags & native::CREATE_NO_RESIDENCY != 0,
        };
        let made = if shared {
            // The one owner: the renderer's device with all its features, and the mirror options the renderer wants.
            let opts = tessera_render::device::GpuOptions { surface: a.flags & native::CREATE_SURFACE != 0 };
            match tessera_render::device::create_shared_gpu_with(&opts) {
                Ok(gpu) => Pool::with_gpu_options(gpu, &config, &MirrorOptions::recommended()),
                Err(e) => {
                    eprintln!("tessera-native: pool_create: {e}");
                    return status::NO_VULKAN;
                }
            }
        } else {
            Pool::new(&config)
        };
        match made {
            Ok(pool) => {
                if let Some(why) = pool.mirror_fallback() {
                    eprintln!("tessera-native: pool_create: no sparse mirror: {why}");
                }
                a.s_pages = pool.class_pages(PageClass::S);
                a.v_pages = pool.class_pages(PageClass::V);
                n.renderer = Some(Renderer::new(&pool));
                n.pool = Some(Arc::new(pool));
                n.shared = shared;
                status::OK
            }
            Err(e) => pool_status(&e),
        }
    })
}

extern "C" fn pool_alloc(p: *mut c_void) -> u32 {
    with_args::<native::PoolAllocArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        let Some(pool) = n.pool.as_ref() else { return status::POOL_STATE };
        let Some(class) = class_of(a.class) else { return status::BAD_ARGUMENT };
        match pool.alloc_pages(class, a.count) {
            Ok(run) => {
                a.first_page = run.first.0;
                status::OK
            }
            Err(e) => pool_status(&e),
        }
    })
}

extern "C" fn pool_free(p: *mut c_void) -> u32 {
    with_args::<native::PoolFreeArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        let Some(pool) = n.pool.as_ref() else { return status::POOL_STATE };
        let Some(class) = class_of(a.class) else { return status::BAD_ARGUMENT };
        let run = tessera_pool::PageRun { class, first: PageIndex(a.first_page), count: a.count };
        match pool.free_pages(run) {
            Ok(()) => status::OK,
            Err(e) => pool_status(&e),
        }
    })
}

extern "C" fn pool_map(p: *mut c_void) -> u32 {
    with_args::<native::PoolMapArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        let Some(pool) = n.pool.as_ref() else { return status::POOL_STATE };
        let Some(class) = class_of(a.class) else { return status::BAD_ARGUMENT };
        if a.count == 0 || a.reserved != 0 {
            return status::BAD_ARGUMENT;
        }
        let pages: Vec<PageIndex> = if a.pages != 0 {
            if !(a.pages as usize).is_multiple_of(4) {
                return status::BAD_ARGUMENT;
            }
            // SAFETY: the caller promises `pages` points to `count` readable u32 values (the contract of
            // `PoolMapArgs`); alignment was checked above.
            let raw = unsafe { std::slice::from_raw_parts(a.pages as *const u32, a.count as usize) };
            raw.iter().map(|&i| PageIndex(i)).collect()
        } else {
            let Some(end) = a.first_page.checked_add(a.count) else { return status::BAD_ARGUMENT };
            (a.first_page..end).map(PageIndex).collect()
        };
        // SAFETY: the caller promises that the slots from `address` are address space it owns and no
        // one else uses (the contract of `PoolMapArgs`).
        match unsafe { pool.map_pages(class, &pages, a.address as *mut u8) } {
            Ok(()) => status::OK,
            Err(e) => pool_status(&e),
        }
    })
}

extern "C" fn pool_unmap(p: *mut c_void) -> u32 {
    with_args::<native::PoolUnmapArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        let Some(pool) = n.pool.as_ref() else { return status::POOL_STATE };
        let restore = if a.flags & native::UNMAP_FORGET != 0 {
            Restore::Forget
        } else if a.flags & native::UNMAP_RESTORE_READ_WRITE != 0 {
            Restore::ReadWrite
        } else {
            Restore::NoAccess
        };
        // SAFETY: as for `pool_map`: the slots are the caller's address space (with `UNMAP_FORGET` the
        // address space is not touched at all).
        match unsafe { pool.unmap(a.address as *mut u8, a.count, restore) } {
            Ok(_) => status::OK,
            Err(e) => pool_status(&e),
        }
    })
}

/// What a failed batch or forget call reports in its block.
fn batch_status(e: &tessera_pool::BatchError) -> u32 {
    eprintln!("tessera-native: {} (entry {:?}, reason {})", e.error, e.index, e.reason);
    if e.rollback_failed {
        return status::ROLLBACK_FAILED;
    }
    pool_status(&e.error)
}

extern "C" fn pool_map_batch(p: *mut c_void) -> u32 {
    with_args::<native::PoolMapBatchArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        let Some(pool) = n.pool.as_ref() else { return status::POOL_STATE };
        a.pages_mapped = 0;
        a.failed_entry = u32::MAX;
        a.reason = native::fail::NONE;
        a.elapsed_ns = 0;
        if a.flags != 0 || a.count == 0 || a.count > native::BATCH_MAX {
            a.reason = native::fail::BAD_ARGUMENT;
            return status::BAD_ARGUMENT;
        }
        let t = std::time::Instant::now();
        // SAFETY: the caller promises `entries` points to `count` readable entries (the contract of `PoolMapBatchArgs`).
        let Some(entries) = (unsafe { caller_slice::<native::MapBatchEntry>(a.entries, u64::from(a.count)) }) else {
            a.reason = native::fail::BAD_ARGUMENT;
            return status::BAD_ARGUMENT;
        };
        let mut reqs = Vec::with_capacity(entries.len());
        for (i, e) in entries.iter().enumerate() {
            let fail_arg = |a: &mut native::PoolMapBatchArgs, reason: u32| {
                a.failed_entry = i as u32;
                a.reason = reason;
                status::BAD_ARGUMENT
            };
            if e.reserved != 0 || e.count == 0 {
                return fail_arg(a, native::fail::BAD_ARGUMENT);
            }
            let Some(class) = class_of(e.class) else { return fail_arg(a, native::fail::NO_CLASS) };
            let pages: Vec<PageIndex> = if e.pages != 0 {
                // SAFETY: the caller promises `pages` points to `count` readable u32 values (the contract of `MapBatchEntry`).
                match unsafe { caller_slice::<u32>(e.pages, u64::from(e.count)) } {
                    Some(raw) => raw.iter().map(|&x| PageIndex(x)).collect(),
                    None => return fail_arg(a, native::fail::BAD_ARGUMENT),
                }
            } else {
                let Some(end) = e.first_page.checked_add(e.count) else { return fail_arg(a, native::fail::PAGE_RANGE) };
                (e.first_page..end).map(PageIndex).collect()
            };
            reqs.push(MapRequest { class, pages, address: e.address });
        }
        // SAFETY: the caller promises the slots of every entry are address space it owns and no one else uses (the contract
        // of `PoolMapBatchArgs`).
        let r = unsafe { pool.map_batch(&reqs) };
        a.elapsed_ns = t.elapsed().as_nanos() as u64;
        a.epoch = pool.epoch();
        match r {
            Ok(pages) => {
                a.pages_mapped = pages;
                status::OK
            }
            Err(e) => {
                a.failed_entry = e.index.map_or(u32::MAX, |i| i as u32);
                a.reason = e.reason;
                batch_status(&e)
            }
        }
    })
}

extern "C" fn pool_forget_ranges(p: *mut c_void) -> u32 {
    with_args::<native::PoolForgetRangesArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        let Some(pool) = n.pool.as_ref() else { return status::POOL_STATE };
        a.slots_forgotten = 0;
        a.failed_range = u32::MAX;
        a.reason = native::fail::NONE;
        a.elapsed_ns = 0;
        if a.flags != 0 || a.count == 0 || a.count > native::BATCH_MAX {
            a.reason = native::fail::BAD_ARGUMENT;
            return status::BAD_ARGUMENT;
        }
        let t = std::time::Instant::now();
        // SAFETY: the caller promises `ranges` points to `count` readable entries (the contract of `PoolForgetRangesArgs`).
        let Some(ranges) = (unsafe { caller_slice::<native::ForgetRange>(a.ranges, u64::from(a.count)) }) else {
            a.reason = native::fail::BAD_ARGUMENT;
            return status::BAD_ARGUMENT;
        };
        if let Some(i) = ranges.iter().position(|r| r.reserved != 0) {
            a.failed_range = i as u32;
            a.reason = native::fail::BAD_ARGUMENT;
            return status::BAD_ARGUMENT;
        }
        let list: Vec<(u64, u32)> = ranges.iter().map(|r| (r.address, r.count)).collect();
        let r = pool.forget_ranges(&list);
        a.elapsed_ns = t.elapsed().as_nanos() as u64;
        a.epoch = pool.epoch();
        match r {
            Ok(n) => {
                a.slots_forgotten = n;
                status::OK
            }
            Err(e) => {
                a.failed_range = e.index.map_or(u32::MAX, |i| i as u32);
                a.reason = e.reason;
                batch_status(&e)
            }
        }
    })
}

extern "C" fn pool_stats(p: *mut c_void) -> u32 {
    with_args::<native::PoolStatsArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        let Some(pool) = n.pool.as_ref() else { return status::POOL_STATE };
        if a.flags != 0 || a.reserved != 0 {
            return status::BAD_ARGUMENT;
        }
        let s = pool.snapshot();
        a.epoch = s.counters.epoch;
        a.map_batch_calls = s.counters.map_batch_calls;
        a.map_batch_entries = s.counters.map_batch_entries;
        a.pages_mapped = s.stats.pages_mapped;
        a.mmap_calls = s.stats.map_calls;
        a.pages_unmapped = s.stats.pages_unmapped;
        a.forget_calls = s.counters.forget_calls;
        a.slots_forgotten = s.counters.slots_forgotten;
        a.map_ns = s.counters.map_ns;
        a.forget_ns = s.counters.forget_ns;
        a.shmem_bytes = s.shmem_bytes;
        a.vram_bytes = s.vram_bytes;
        a.pages_allocated_s = s.pages_allocated[0];
        a.pages_allocated_v = s.pages_allocated[1];
        a.mapped_slots = s.mapped_slots;
        a.binds_sent = s.stats.binds_sent;
        a.flushes = s.stats.flushes;
        a.failures = s.counters.failures;
        status::OK
    })
}

extern "C" fn submit_batch(p: *mut c_void) -> u32 {
    with_args::<native::SubmitBatchArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        let Some(r) = n.renderer.as_mut() else { return status::POOL_STATE };
        if a.words == 0 {
            a.records_read = 0;
            return status::OK;
        }
        if a.records == 0 || !(a.records as usize).is_multiple_of(8) {
            return status::BAD_ARGUMENT;
        }
        // SAFETY: the caller promises `records` points to `words` readable u64 values that nothing
        // writes during the call (the contract of `SubmitBatchArgs`); alignment was checked above.
        let words = unsafe { std::slice::from_raw_parts(a.records as *const u64, a.words as usize) };
        let before = r.stats().records;
        let result = r.replay_batch(words);
        a.records_read = r.stats().records - before;
        match result {
            Ok(_) => status::OK,
            Err(RenderError::BadRecords(e)) => {
                eprintln!("tessera-native: {e}");
                status::BAD_RECORDS
            }
            Err(e) => {
                eprintln!("tessera-native: {e}");
                status::FAILED
            }
        }
    })
}

/// FNV-1a over little-endian `u64` words, as documented on [`native::SelfTestArgs`].
fn checksum(bytes: &[u8]) -> u64 {
    bytes.as_chunks::<8>().0.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, w| (h ^ u64::from_le_bytes(*w)).wrapping_mul(0x100_0000_01b3))
}

/// The word `w` of the pattern that mode 1 of `pool_selftest` writes.
fn pattern_word(seed: u64, w: u64) -> u64 {
    let x = seed.wrapping_add(w).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^ (x >> 29)
}

extern "C" fn pool_selftest(p: *mut c_void) -> u32 {
    with_args::<native::SelfTestArgs>(p, |a, st| {
        let Some(n) = st.as_mut() else { return status::NOT_INITIALISED };
        let Some(pool) = n.pool.as_ref() else { return status::POOL_STATE };
        const MAX: u64 = 256 << 20;
        if a.len == 0 || a.len > MAX || !a.len.is_multiple_of(8) || a.mode > 1 || a.reserved != 0 {
            return status::BAD_ARGUMENT;
        }
        let mut run = || -> Result<(), PoolError> {
            let (buffer, offset) = pool.gpu_view(a.address, a.len)?;
            let mut host = HostBuffer::new(pool.gpu(), a.len as usize)?;
            if a.mode == 1 {
                for (w, chunk) in host.bytes_mut().as_chunks_mut::<8>().0.iter_mut().enumerate() {
                    *chunk = pattern_word(a.seed, w as u64).to_le_bytes();
                }
                a.checksum = checksum(host.bytes());
            } else {
                host.bytes_mut().fill(0);
            }
            let t = std::time::Instant::now();
            let info = pool.flush_binds_blocking()?;
            a.flush_us = t.elapsed().as_micros() as u64;
            a.binds = info.binds as u32;
            let t = std::time::Instant::now();
            pool.submit_synced(|dev, cb| {
                let (src, dst) = if a.mode == 1 { (host.buffer, buffer) } else { (buffer, host.buffer) };
                let region = if a.mode == 1 {
                    vk::BufferCopy { src_offset: 0, dst_offset: offset, size: a.len }
                } else {
                    vk::BufferCopy { src_offset: offset, dst_offset: 0, size: a.len }
                };
                // SAFETY: both buffers are live and the region lies inside them (checked by `gpu_view`
                // and the host buffer's size); the command buffer is recording.
                unsafe { dev.cmd_copy_buffer(cb, src, dst, &[region]) };
            })?;
            a.gpu_us = t.elapsed().as_micros() as u64;
            if a.mode == 0 {
                a.checksum = checksum(host.bytes());
            }
            Ok(())
        };
        match run() {
            Ok(()) => status::OK,
            Err(e) => pool_status(&e),
        }
    })
}

extern "C" fn pool_protect(p: *mut c_void) -> u32 {
    with_args::<native::ProtectArgs>(p, |a, _| {
        if a.len == 0 || !a.address.is_multiple_of(4096) || a.mode > native::PROTECT_NONE {
            return status::BAD_ARGUMENT;
        }
        let call = |prot: i32| {
            // SAFETY: the caller promises the range is memory it owns (the contract of `ProtectArgs`);
            // `mprotect` only changes its access.
            unsafe { libc::mprotect(a.address as *mut c_void, a.len as usize, prot) }
        };
        a.failures = 0;
        a.last_errno = 0;
        let mut failed = |r: i32| {
            if r != 0 {
                a.failures += 1;
                a.last_errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
            }
        };
        let t = std::time::Instant::now();
        let rw = libc::PROT_READ | libc::PROT_WRITE;
        match a.mode {
            native::PROTECT_ALTERNATE => {
                for i in 0..a.iterations {
                    failed(call(if i % 2 == 0 { libc::PROT_NONE } else { rw }));
                }
                if a.iterations % 2 == 1 {
                    failed(call(rw));
                }
            }
            native::PROTECT_READ_WRITE => failed(call(rw)),
            _ => failed(call(libc::PROT_NONE)),
        }
        a.total_ns = t.elapsed().as_nanos() as u64;
        if a.failures == 0 { status::OK } else { status::FAILED }
    })
}

/// Runs `f` on the argument block `p` without taking the global state lock (the live entries).
fn with_live_args<A>(p: *mut c_void, f: impl FnOnce(&mut A) -> u32) -> u32 {
    if p.is_null() || !(p as usize).is_multiple_of(std::mem::align_of::<A>()) {
        return status::BAD_ARGUMENT;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: as in `with_args`: the caller passes a block of type `A` that nothing else touches during the call.
        f(unsafe { &mut *p.cast::<A>() })
    }))
    .unwrap_or_else(|_| {
        eprintln!("tessera-native: panic inside a live entry");
        status::FAILED
    })
}

fn live_handle() -> Option<Arc<Live>> {
    LIVE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Makes a slice of `count` `T` from a caller's address; `None` for a null or misaligned address with a count above 0.
///
/// SAFETY (for the callers): the caller of the entry promises the memory holds `count` readable values that nothing
/// writes during the call (the contract of the block).
unsafe fn caller_slice<'a, T>(addr: u64, count: u64) -> Option<&'a [T]> {
    if count == 0 {
        return Some(&[]);
    }
    if addr == 0 || !(addr as usize).is_multiple_of(std::mem::align_of::<T>()) {
        return None;
    }
    // SAFETY: see above.
    Some(unsafe { std::slice::from_raw_parts(addr as *const T, usize::try_from(count).ok()?) })
}

extern "C" fn live_init(p: *mut c_void) -> u32 {
    with_live_args::<native::LiveInitArgs>(p, |a| {
        if a.reserved != 0 || a.flags & !(native::LIVE_ASYNC_STAGE | native::LIVE_BLOCK_PIPELINES | native::LIVE_WINDOW | native::LIVE_WINDOW_DEFERRED | native::LIVE_USE_POOL) != 0 || (a.flags & native::LIVE_WINDOW_DEFERRED != 0 && a.flags & native::LIVE_WINDOW == 0) {
            return status::BAD_ARGUMENT;
        }
        // The pool of `pool_create` with `CREATE_SHARED_RENDERER_DEVICE`, when the caller asks for it.
        let shared_pool = if a.flags & native::LIVE_USE_POOL != 0 {
            let st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            match st.as_ref().filter(|n| n.shared).and_then(|n| n.pool.clone()) {
                Some(p) => Some(p),
                None => return status::POOL_STATE,
            }
        } else {
            None
        };
        if live_handle().is_some() || LIVE_STARTING.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return status::POOL_STATE;
        }
        let mut cfg = LiveConfig::new(a.title_base, a.title_span);
        if a.pool_bytes != 0 {
            cfg.pool_bytes = a.pool_bytes;
        }
        if a.view_heap_slots != 0 {
            cfg.view_heap_slots = a.view_heap_slots;
        }
        if a.pipeline_threads != 0 {
            cfg.pipeline_threads = a.pipeline_threads as usize;
        }
        if a.present_every != 0 {
            cfg.present_every = a.present_every;
        }
        if a.queue_depth != 0 {
            cfg.queue_depth = a.queue_depth as usize;
        }
        cfg.pool = shared_pool;
        cfg.window = a.flags & native::LIVE_WINDOW != 0;
        cfg.window_deferred = a.flags & native::LIVE_WINDOW_DEFERRED != 0;
        cfg.async_stage = a.flags & native::LIVE_ASYNC_STAGE != 0;
        cfg.block_pipelines |= a.flags & native::LIVE_BLOCK_PIPELINES != 0;
        if a.data_dir != 0 {
            // SAFETY: the caller promises a NUL-terminated string (the contract of `LiveInitArgs::data_dir`).
            let s = unsafe { std::ffi::CStr::from_ptr(a.data_dir as *const std::ffi::c_char) };
            cfg.data_dir = Some(std::path::PathBuf::from(s.to_string_lossy().into_owned()));
        }
        let made = Live::start(cfg);
        LIVE_STARTING.store(false, std::sync::atomic::Ordering::Release);
        match made {
            Ok(l) => {
                let name = l.device_name.as_bytes();
                let n = name.len().min(native::LIVE_DEVICE_NAME_BYTES - 1);
                a.device_name = [0; native::LIVE_DEVICE_NAME_BYTES];
                a.device_name[..n].copy_from_slice(&name[..n]);
                *LIVE.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(l));
                status::OK
            }
            Err(RenderError::Memory(m)) => {
                eprintln!("tessera-native: live_init: {m}");
                status::BAD_ARGUMENT
            }
            Err(e) => {
                eprintln!("tessera-native: live_init: {e}");
                status::NO_VULKAN
            }
        }
    })
}

extern "C" fn live_submit(p: *mut c_void) -> u32 {
    with_live_args::<native::LiveSubmitArgs>(p, |a| {
        let Some(live) = live_handle() else { return status::NOT_LIVE };
        if a.flags != 0 || a.reserved != 0 {
            return status::BAD_ARGUMENT;
        }
        // SAFETY: the caller promises the three ranges (the contract of `LiveSubmitArgs`).
        let (defs, queue, recs) = unsafe { (caller_slice::<u64>(a.definitions, a.definitions_words), caller_slice::<u64>(a.queue, a.queue_words), caller_slice::<native::LiveRecording>(a.recordings, u64::from(a.recording_count))) };
        let (Some(defs), Some(queue), Some(recs)) = (defs, queue, recs) else { return status::BAD_ARGUMENT };
        let mut recordings = Vec::with_capacity(recs.len());
        for r in recs {
            // SAFETY: as above, for each recording's words.
            let Some(w) = (unsafe { caller_slice::<u64>(r.words, r.count) }) else { return status::BAD_ARGUMENT };
            recordings.push((r.tag, w));
        }
        let batch = OwnedBatch::from_slices(defs, recordings, queue);
        if let Err(e) = batch.validate() {
            eprintln!("tessera-native: live_submit: {e}");
            return status::BAD_RECORDS;
        }
        match live.submit(batch) {
            Ok(serial) => {
                a.serial = serial;
                a.state = native::live_state::RUNNING;
                status::OK
            }
            Err(state) => {
                a.state = state;
                status::DEVICE_LOST
            }
        }
    })
}

extern "C" fn live_wait(p: *mut c_void) -> u32 {
    with_live_args::<native::LiveWaitArgs>(p, |a| {
        let Some(live) = live_handle() else { return status::NOT_LIVE };
        if a.reserved != 0 || a.flags & !native::LIVE_WAIT_POLL != 0 {
            return status::BAD_ARGUMENT;
        }
        let g = if a.flags & native::LIVE_WAIT_POLL != 0 { live.progress() } else { live.wait(a.after, std::time::Duration::from_millis(u64::from(a.timeout_ms))) };
        a.completed = g.completed;
        a.submitted = g.submitted;
        a.executes = g.executes;
        a.presents = g.presents;
        a.issued = g.issued;
        a.dropped = g.dropped;
        a.unready = g.unready;
        a.refused = g.refused;
        a.pages_copied = g.pages_copied;
        a.state = g.state;
        if g.state == native::live_state::RUNNING { status::OK } else { status::DEVICE_LOST }
    })
}

extern "C" fn live_presented(p: *mut c_void) -> u32 {
    with_live_args::<native::LivePresentedArgs>(p, |a| {
        let Some(live) = live_handle() else { return status::NOT_LIVE };
        let Some(pic) = live.latest_presented() else {
            a.bytes = 0;
            a.present_number = 0;
            return status::OK;
        };
        a.bytes = pic.image.pixels.len() as u64;
        a.present_number = pic.number;
        a.width = pic.image.width;
        a.height = pic.image.height;
        if a.buffer != 0 {
            if a.capacity < a.bytes {
                return status::BAD_ARGUMENT;
            }
            // SAFETY: the caller promises `capacity` writable bytes at `buffer` (the contract of `LivePresentedArgs`).
            unsafe { std::ptr::copy_nonoverlapping(pic.image.pixels.as_ptr(), a.buffer as *mut u8, pic.image.pixels.len()) };
        }
        status::OK
    })
}

/// Copies `text` into a NUL-terminated message block, cut at the block's size.
fn put_message(dst: &mut [u8; native::LIVE_MESSAGE_BYTES], text: &str) {
    *dst = [0; native::LIVE_MESSAGE_BYTES];
    let mut n = text.len().min(native::LIVE_MESSAGE_BYTES - 1);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    dst[..n].copy_from_slice(&text.as_bytes()[..n]);
}

extern "C" fn live_target(p: *mut c_void) -> u32 {
    with_live_args::<native::LiveTargetArgs>(p, |a| {
        let Some(live) = live_handle() else { return status::NOT_LIVE };
        if a.flags != 0 {
            return status::BAD_ARGUMENT;
        }
        let request = match a.mode {
            native::target_mode::OFF => TargetRequest::Off,
            native::target_mode::OWN_WINDOW => TargetRequest::Own,
            native::target_mode::WINE_X11_DRAWABLE if a.drawable != 0 => TargetRequest::X11 { drawable: a.drawable },
            _ => return status::BAD_ARGUMENT,
        };
        a.width = 0;
        a.height = 0;
        match live.set_target(request) {
            Ok(info) => {
                a.width = info.size.0;
                a.height = info.size.1;
                put_message(&mut a.message, &info.message);
                status::OK
            }
            Err(e) => {
                eprintln!("tessera-native: live_target {request:?}: {e}");
                put_message(&mut a.message, &e);
                status::FAILED
            }
        }
    })
}

extern "C" fn shutdown(p: *mut c_void) -> u32 {
    if let Some(live) = LIVE.write().unwrap_or_else(|e| e.into_inner()).take() {
        live.shutdown();
    }
    with_args::<native::ShutdownArgs>(p, |_, st| {
        // Dropping `Native` drops the renderer first, then the pool.
        *st = None;
        status::OK
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use native::*;

    /// Pure CPU: the live entries before `live_init`, with bad blocks, and with a range that is refused before any
    /// device is made. (`live_init` with a good range makes a Vulkan device; that is the coordinator's card run.)
    #[test]
    fn live_entries_refuse_before_init_and_bad_ranges() {
        let call = |i: u32, a: *mut c_void| (__wine_unix_call_funcs[i as usize])(a);
        let mut sub = LiveSubmitArgs::default();
        assert_eq!(call(entry::LIVE_SUBMIT, (&raw mut sub).cast()), status::NOT_LIVE);
        let mut wait = LiveWaitArgs { flags: LIVE_WAIT_POLL, ..Default::default() };
        assert_eq!(call(entry::LIVE_WAIT, (&raw mut wait).cast()), status::NOT_LIVE);
        let mut pic = LivePresentedArgs::default();
        assert_eq!(call(entry::LIVE_PRESENTED, (&raw mut pic).cast()), status::NOT_LIVE);
        let mut tgt = LiveTargetArgs { mode: target_mode::WINE_X11_DRAWABLE, drawable: 5, ..Default::default() };
        assert_eq!(call(entry::LIVE_TARGET, (&raw mut tgt).cast()), status::NOT_LIVE);
        let mut deferred_alone = LiveInitArgs { title_base: 0x10000, title_span: 0x10000, flags: LIVE_WINDOW_DEFERRED, ..Default::default() };
        assert_eq!(call(entry::LIVE_INIT, (&raw mut deferred_alone).cast()), status::BAD_ARGUMENT, "deferred without a window");
        assert_eq!(call(entry::LIVE_SUBMIT, std::ptr::null_mut()), status::BAD_ARGUMENT);
        let mut bad = LiveInitArgs { title_base: 0x10001, title_span: 0x10000, ..Default::default() };
        assert_eq!(call(entry::LIVE_INIT, (&raw mut bad).cast()), status::BAD_ARGUMENT, "an unaligned title range");
        let mut bad = LiveInitArgs { title_base: 0x10000, title_span: 0x10000, reserved: 1, ..Default::default() };
        assert_eq!(call(entry::LIVE_INIT, (&raw mut bad).cast()), status::BAD_ARGUMENT);
        assert_eq!(std::mem::size_of::<LiveInitArgs>(), 120);
    }

    /// Pure CPU, touches no global state: the new pool entries refuse a null or misaligned block.
    #[test]
    fn new_pool_entries_refuse_bad_blocks() {
        let call = |i: u32, a: *mut c_void| (__wine_unix_call_funcs[i as usize])(a);
        for e in [entry::POOL_MAP_BATCH, entry::POOL_FORGET_RANGES, entry::POOL_STATS] {
            assert_eq!(call(e, std::ptr::null_mut()), status::BAD_ARGUMENT, "entry {e}");
            let mut buf = [0u64; 32];
            let misaligned = (buf.as_mut_ptr().cast::<u8>().wrapping_add(4)).cast::<c_void>();
            assert_eq!(call(e, misaligned), status::BAD_ARGUMENT, "entry {e}");
        }
        assert_eq!(__wine_unix_call_funcs.len(), entry::COUNT);
    }

    /// Needs a Vulkan device (the pool of `pool_create`); NOT run by the agent that wrote it.
    /// Run by the orchestrator, alone, with the kernel log checked afterwards:
    /// `cargo test -p tessera-native --lib --offline -- --ignored --test-threads=1 batch_entries_on_the_shared_pool`
    /// Expected: `1 passed`, and the stderr text of one refused batch ("tessera-native: ... not allocated").
    #[test]
    #[ignore = "creates a Vulkan device"]
    fn batch_entries_on_the_shared_pool() {
        let call = |i: u32, a: *mut c_void| (__wine_unix_call_funcs[i as usize])(a);
        let mut init_args = InitArgs { abi_version: ABI_VERSION, ..Default::default() };
        assert_eq!(call(entry::INIT, (&raw mut init_args).cast()), status::OK);
        let area = tessera_pool::reserve(16 * 65536).unwrap();
        let mut create = PoolCreateArgs { s_bytes: 8 << 20, chunk_bytes: 8 << 20, mirror_base: area as u64, mirror_span: 16 * 65536, flags: CREATE_SHARED_RENDERER_DEVICE, ..Default::default() };
        assert_eq!(call(entry::POOL_CREATE, (&raw mut create).cast()), status::OK);
        let mut alloc = PoolAllocArgs { class: 0, count: 8, ..Default::default() };
        assert_eq!(call(entry::POOL_ALLOC, (&raw mut alloc).cast()), status::OK);
        let f = alloc.first_page;
        let list = [f + 2, f, f + 1];
        let entries = [
            MapBatchEntry { address: area as u64, pages: list.as_ptr() as u64, class: 0, count: 3, ..Default::default() },
            MapBatchEntry { address: area as u64 + 4 * 65536, class: 0, count: 2, first_page: f + 5, ..Default::default() },
            MapBatchEntry { address: area as u64 + 8 * 65536, class: 0, count: 1, first_page: f + 2, ..Default::default() },
        ];
        let mut batch = PoolMapBatchArgs { entries: entries.as_ptr() as u64, count: 3, ..Default::default() };
        assert_eq!(call(entry::POOL_MAP_BATCH, (&raw mut batch).cast()), status::OK);
        assert_eq!((batch.pages_mapped, batch.epoch), (6, 1));
        // SAFETY: slots 0 and 8 are mapped read-write and show page `f + 2`.
        unsafe {
            area.cast::<u64>().write(0x77);
            assert_eq!(area.add(8 * 65536).cast::<u64>().read(), 0x77, "alias in a batch");
        }
        // A batch whose second entry names an unallocated page changes nothing.
        let bad = [entries[0], MapBatchEntry { address: area as u64 + 10 * 65536, class: 0, count: 1, first_page: f + 9, ..Default::default() }];
        let mut b2 = PoolMapBatchArgs { entries: bad.as_ptr() as u64, count: 2, ..Default::default() };
        assert_eq!(call(entry::POOL_MAP_BATCH, (&raw mut b2).cast()), status::BAD_ARGUMENT);
        assert_eq!((b2.failed_entry, b2.reason, b2.epoch), (1, fail::NOT_ALLOCATED, 1));
        let ranges = [ForgetRange { address: area as u64, count: 3, reserved: 0 }, ForgetRange { address: area as u64 + 12 * 65536, count: 1, reserved: 0 }];
        let mut fg = PoolForgetRangesArgs { ranges: ranges.as_ptr() as u64, count: 2, ..Default::default() };
        assert_eq!(call(entry::POOL_FORGET_RANGES, (&raw mut fg).cast()), status::OK);
        assert_eq!((fg.slots_forgotten, fg.epoch), (3, 2));
        let mut stats = PoolStatsArgs::default();
        assert_eq!(call(entry::POOL_STATS, (&raw mut stats).cast()), status::OK);
        assert_eq!((stats.epoch, stats.map_batch_calls, stats.map_batch_entries, stats.pages_mapped, stats.forget_calls, stats.slots_forgotten), (2, 1, 3, 6, 1, 3));
        assert_eq!((stats.pages_allocated_s, stats.mapped_slots, stats.failures[fail::NOT_ALLOCATED as usize]), (8, 3, 1));
        assert!(stats.shmem_bytes >= 8 << 20);
        let mut down = ShutdownArgs::default();
        assert_eq!(call(entry::SHUTDOWN, (&raw mut down).cast()), status::OK);
        // SAFETY: the range came from `reserve`; the pool is gone.
        unsafe { tessera_pool::release(area, 16 * 65536).unwrap() };
    }

    /// The state is global, so every call of the entries runs in this one test.
    #[test]
    fn entries_work_without_wine() {
        let call = |f: EntryFn, a: *mut c_void| f(a);
        let mut init_args = InitArgs { abi_version: ABI_VERSION, ..Default::default() };
        let mut bad = InitArgs { abi_version: 999, ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::INIT as usize], (&raw mut bad).cast()), status::BAD_ABI);
        let area = tessera_pool::reserve(10 * 65536).unwrap();
        let mut create = PoolCreateArgs { s_bytes: 4 << 20, v_bytes: 0, chunk_bytes: 1 << 20, mirror_base: area as u64, mirror_span: 10 * 65536, ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_CREATE as usize], (&raw mut create).cast()), status::NOT_INITIALISED);
        assert_eq!(call(__wine_unix_call_funcs[entry::INIT as usize], (&raw mut init_args).cast()), status::OK);
        assert_eq!(init_args.pid, std::process::id());
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_CREATE as usize], std::ptr::null_mut()), status::BAD_ARGUMENT);
        let r = call(__wine_unix_call_funcs[entry::POOL_CREATE as usize], (&raw mut create).cast());
        if r == status::NO_VULKAN {
            eprintln!("SKIP entries_work_without_wine: no Vulkan");
            return;
        }
        assert_eq!(r, status::OK);
        assert_eq!(create.s_pages, 64);
        assert_eq!(std::mem::size_of_val(&create), 56);
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_CREATE as usize], (&raw mut create).cast()), status::POOL_STATE);

        let mut alloc = PoolAllocArgs { class: 0, count: 8, ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_ALLOC as usize], (&raw mut alloc).cast()), status::OK);
        let pages: [u32; 8] = [3, 1, 7, 0, 5, 2, 6, 4].map(|i| alloc.first_page + i);
        let mut map = PoolMapArgs { address: area as u64, pages: pages.as_ptr() as u64, class: 0, count: 8, ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_MAP as usize], (&raw mut map).cast()), status::OK);
        let mut alias = PoolMapArgs { address: area as u64 + 8 * 65536, class: 0, count: 1, first_page: pages[0], ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_MAP as usize], (&raw mut alias).cast()), status::OK);
        // SAFETY: the area is mapped read-write at these slots.
        unsafe {
            area.cast::<u64>().write(0x1234_5678);
            assert_eq!(area.add(8 * 65536).cast::<u64>().read(), 0x1234_5678);
        }
        // The GPU sees the mapped pages through the sparse mirror in title order.
        // SAFETY: the 8 slots are mapped read-write.
        unsafe {
            for i in 0..8usize {
                area.add(i * 65536).cast::<u64>().write(0x1111 * (i as u64 + 1));
            }
        }
        let mut st = SelfTestArgs { address: area as u64, len: 8 * 65536, mode: 0, ..Default::default() };
        let r = call(__wine_unix_call_funcs[entry::POOL_SELFTEST as usize], (&raw mut st).cast());
        assert_eq!(r, status::OK);
        // SAFETY: as above.
        let seen = unsafe { std::slice::from_raw_parts(area.cast::<u8>(), 8 * 65536) };
        assert_eq!(st.checksum, checksum(seen), "the GPU read the same bytes through the mirror");
        let mut st = SelfTestArgs { address: area as u64 + 65536, len: 2 * 65536, seed: 77, mode: 1, ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_SELFTEST as usize], (&raw mut st).cast()), status::OK);
        // SAFETY: as above.
        let written = unsafe { std::slice::from_raw_parts(area.add(65536), 2 * 65536) };
        assert_eq!(st.checksum, checksum(written), "the GPU wrote through the mirror and the CPU sees it");
        let mut st = SelfTestArgs { address: area as u64, len: 3, ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_SELFTEST as usize], (&raw mut st).cast()), status::BAD_ARGUMENT);
        let mut prot = ProtectArgs { address: area as u64, len: 65536, iterations: 101, mode: PROTECT_ALTERNATE, ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_PROTECT as usize], (&raw mut prot).cast()), status::OK);
        assert_eq!(prot.failures, 0);
        // SAFETY: the page is read-write again after an odd count of alternations.
        unsafe { area.write(5) };
        let mut prot = ProtectArgs { address: area as u64 + 1, len: 1, mode: PROTECT_NONE, ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_PROTECT as usize], (&raw mut prot).cast()), status::BAD_ARGUMENT);

        let mut bad_class = PoolAllocArgs { class: 5, count: 1, ..Default::default() };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_ALLOC as usize], (&raw mut bad_class).cast()), status::BAD_ARGUMENT);
        let mut free = PoolFreeArgs { class: 0, first_page: alloc.first_page, count: 8, reserved: 0 };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_FREE as usize], (&raw mut free).cast()), status::BAD_ARGUMENT, "still mapped");

        // A batch of two records.
        let words = [
            tessera_proto::RecordHeader { opcode: tessera_proto::Opcode::Close as u16, words: 1, object: tessera_proto::ObjectId(0) }.to_word(),
            tessera_proto::RecordHeader { opcode: tessera_proto::Opcode::Present as u16, words: 2, object: tessera_proto::ObjectId(0) }.to_word(),
            0,
        ];
        let mut batch = SubmitBatchArgs { records: words.as_ptr() as u64, words: 3, records_read: 0 };
        assert_eq!(call(__wine_unix_call_funcs[entry::SUBMIT_BATCH as usize], (&raw mut batch).cast()), status::OK);
        assert_eq!(batch.records_read, 2);
        let damaged = [0xffffu64];
        let mut batch = SubmitBatchArgs { records: damaged.as_ptr() as u64, words: 1, records_read: 9 };
        assert_eq!(call(__wine_unix_call_funcs[entry::SUBMIT_BATCH as usize], (&raw mut batch).cast()), status::BAD_RECORDS);
        assert_eq!(batch.records_read, 0);

        let mut unmap = PoolUnmapArgs { address: area as u64, count: 9, flags: 0 };
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_UNMAP as usize], (&raw mut unmap).cast()), status::OK);
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_FREE as usize], (&raw mut free).cast()), status::OK);
        let mut down = ShutdownArgs::default();
        assert_eq!(call(__wine_unix_call_funcs[entry::SHUTDOWN as usize], (&raw mut down).cast()), status::OK);
        assert_eq!(call(__wine_unix_call_funcs[entry::POOL_ALLOC as usize], (&raw mut alloc).cast()), status::NOT_INITIALISED);
        // SAFETY: the range came from `reserve`.
        unsafe { tessera_pool::release(area, 10 * 65536).unwrap() };
    }
}
