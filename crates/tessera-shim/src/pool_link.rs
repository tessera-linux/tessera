//! The pool's unix entries as calls (docs/research/32-pool-abi.md): what the facade's pool bridge needs from
//! `tessera_native.so`. Windows-side code of step A of docs/research/31; the layouts are `tessera_proto::native`'s.
//!
//! `PoolLink` takes a call closure (the Wine dispatcher in the live build, a fake in the tests). Every method returns a
//! small `Failure` instead of a status: `reason` is a `native::fail` code (0 when the library gave none).

use tessera_proto::native::{self, ForgetRange, MapBatchEntry, PoolAllocArgs, PoolCreateArgs, PoolForgetRangesArgs, PoolFreeArgs, PoolMapBatchArgs, PoolStatsArgs, entry, status};

use crate::unix::{SharedCall, UnixLibrary, initialize, register_shutdown};

/// Why an entry failed: the status, and the library's reason code (0 for none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub status: u32,
    pub reason: u32,
}

/// Class S: system memory shared with the process. Sections are CPU-written memory, so their pages come from it.
pub const CLASS_S: u32 = 0;

/// Sizes of the pool a `PoolLink::create` makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolPlan {
    pub s_bytes: u64,
    pub mirror_base: u64,
    pub mirror_span: u64,
    pub flags: u32,
}

/// The pool's counters as the facade reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub epoch: u64,
    pub mapped_slots: u64,
    pub map_ns: u64,
    pub forget_ns: u64,
    pub shmem_bytes: u64,
    pub vram_bytes: u64,
}

pub type Call = SharedCall;

#[derive(Clone)]
pub struct PoolLink {
    call: Call,
    shared_pid: Option<u32>,
}

impl PoolLink {
    pub fn new(call: Call) -> PoolLink {
        PoolLink { call, shared_pid: None }
    }

    fn run<A>(&self, entry: u32, args: &mut A) -> u32 {
        (self.call)(entry, (args as *mut A).cast())
    }

    /// `INIT` with ABI 4, then `POOL_CREATE` for `plan`.
    pub fn create(&mut self, plan: &PoolPlan) -> Result<(), String> {
        let pid = initialize(&*self.call)?;
        let mut c = PoolCreateArgs { s_bytes: plan.s_bytes, mirror_base: plan.mirror_base, mirror_span: plan.mirror_span, flags: plan.flags, ..Default::default() };
        let st = self.run(entry::POOL_CREATE, &mut c);
        if st != status::OK {
            return Err(format!("POOL_CREATE answered status {st}"));
        }
        self.shared_pid = (plan.flags & native::CREATE_SHARED_RENDERER_DEVICE != 0).then_some(pid);
        Ok(())
    }

    /// Starts the live renderer in the library instance that owns this pool.
    pub fn connect_live(&self, title_base: u64, title_span: u64, flags: u32) -> Result<UnixLibrary, String> {
        let pid = self.shared_pid.ok_or("the bridge has no renderer-capable pool")?;
        let dispatch = self.call.clone();
        let lib = UnixLibrary::connect_initialized(Box::new(move |code, args| dispatch(code, args)), pid, title_base, title_span, flags | native::LIVE_USE_POOL)?;
        register_shutdown(self.call.clone());
        Ok(lib)
    }

    /// `POOL_ALLOC`: a run of `count` class S pages; the first page.
    pub fn alloc(&self, count: u32) -> Result<u32, Failure> {
        let mut a = PoolAllocArgs { class: CLASS_S, count, ..Default::default() };
        match self.run(entry::POOL_ALLOC, &mut a) {
            status::OK => Ok(a.first_page),
            status => Err(Failure { status, reason: 0 }),
        }
    }

    /// `POOL_FREE`.
    pub fn free(&self, first_page: u32, count: u32) -> Result<(), Failure> {
        let mut a = PoolFreeArgs { class: CLASS_S, first_page, count, ..Default::default() };
        match self.run(entry::POOL_FREE, &mut a) {
            status::OK => Ok(()),
            status => Err(Failure { status, reason: 0 }),
        }
    }

    /// `POOL_MAP_BATCH` for runs `(address, first page, pages)`, all or nothing.
    pub fn map_batch(&self, runs: &[(u64, u32, u32)]) -> Result<(), Failure> {
        if runs.is_empty() {
            return Ok(());
        }
        let entries: Vec<MapBatchEntry> = runs.iter().map(|&(address, first_page, count)| MapBatchEntry { address, pages: 0, class: CLASS_S, count, first_page, reserved: 0 }).collect();
        let mut a = PoolMapBatchArgs { entries: entries.as_ptr() as u64, count: entries.len() as u32, ..Default::default() };
        match self.run(entry::POOL_MAP_BATCH, &mut a) {
            status::OK => Ok(()),
            status => Err(Failure { status, reason: a.reason }),
        }
    }

    /// `POOL_FORGET_RANGES` for `(address, slots)`.
    pub fn forget(&self, ranges: &[(u64, u32)]) -> Result<(), Failure> {
        if ranges.is_empty() {
            return Ok(());
        }
        let list: Vec<ForgetRange> = ranges.iter().map(|&(address, count)| ForgetRange { address, count, reserved: 0 }).collect();
        let mut a = PoolForgetRangesArgs { ranges: list.as_ptr() as u64, count: list.len() as u32, ..Default::default() };
        match self.run(entry::POOL_FORGET_RANGES, &mut a) {
            status::OK => Ok(()),
            status => Err(Failure { status, reason: a.reason }),
        }
    }

    /// `POOL_STATS`.
    pub fn stats(&self) -> Option<Stats> {
        let mut a = PoolStatsArgs::default();
        (self.run(entry::POOL_STATS, &mut a) == status::OK).then_some(Stats { epoch: a.epoch, mapped_slots: a.mapped_slots, map_ns: a.map_ns, forget_ns: a.forget_ns, shmem_bytes: a.shmem_bytes, vram_bytes: a.vram_bytes })
    }
}

/// Loads `tessera_native.so` (a Windows path, or the one beside the executable) and returns its dispatcher as a [`Call`].
#[cfg(windows)]
pub fn load(path: Option<&str>) -> Result<Call, String> {
    crate::unix::load_dispatch(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn entries_carry_the_blocks_of_the_abi_and_failures_carry_the_reason() {
        let seen: Arc<Mutex<Vec<(u32, u64, u32)>>> = Arc::default();
        let s2 = seen.clone();
        let call: Call = Arc::new(move |code, p| {
            // SAFETY: the test passes the block type of each entry.
            unsafe {
                match code {
                    entry::INIT => {
                        let a = &mut *p.cast::<native::InitArgs>();
                        assert_eq!(a.abi_version, 4);
                        status::OK
                    }
                    entry::POOL_CREATE => {
                        let a = &*p.cast::<PoolCreateArgs>();
                        s2.lock().unwrap().push((code, a.s_bytes, a.flags));
                        assert_eq!((a.mirror_base, a.mirror_span), (0x1_0000_0000, 1 << 40));
                        status::OK
                    }
                    entry::POOL_ALLOC => {
                        let a = &mut *p.cast::<PoolAllocArgs>();
                        assert_eq!(a.class, 0);
                        a.first_page = 40;
                        status::OK
                    }
                    entry::POOL_MAP_BATCH => {
                        let a = &mut *p.cast::<PoolMapBatchArgs>();
                        let e = std::slice::from_raw_parts(a.entries as *const MapBatchEntry, a.count as usize);
                        s2.lock().unwrap().push((code, e[0].address, e[0].count + e[1].count));
                        assert_eq!((e[1].first_page, e[1].pages, e[1].class), (7, 0, 0));
                        a.reason = native::fail::NOT_ALLOCATED;
                        status::BAD_ARGUMENT
                    }
                    entry::POOL_FORGET_RANGES => {
                        let a = &*p.cast::<PoolForgetRangesArgs>();
                        let r = std::slice::from_raw_parts(a.ranges as *const ForgetRange, a.count as usize);
                        s2.lock().unwrap().push((code, r[0].address, r[0].count));
                        status::OK
                    }
                    entry::POOL_STATS => {
                        let a = &mut *p.cast::<PoolStatsArgs>();
                        a.epoch = 9;
                        status::OK
                    }
                    _ => status::BAD_ARGUMENT,
                }
            }
        });
        let mut l = PoolLink::new(call);
        l.create(&PoolPlan { s_bytes: 1 << 30, mirror_base: 0x1_0000_0000, mirror_span: 1 << 40, flags: native::CREATE_SHARED_RENDERER_DEVICE }).unwrap();
        assert_eq!(l.alloc(4), Ok(40));
        assert_eq!(l.map_batch(&[(0x1_0001_0000, 3, 2), (0x1_0009_0000, 7, 1)]), Err(Failure { status: status::BAD_ARGUMENT, reason: native::fail::NOT_ALLOCATED }));
        l.forget(&[(0x1_0001_0000, 2)]).unwrap();
        assert_eq!(l.stats().unwrap().epoch, 9);
        let s = seen.lock().unwrap();
        assert_eq!(s[0], (entry::POOL_CREATE, 1 << 30, 2));
        assert_eq!(s[1], (entry::POOL_MAP_BATCH, 0x1_0001_0000, 3));
        assert_eq!(s[2], (entry::POOL_FORGET_RANGES, 0x1_0001_0000, 2));
    }
}
