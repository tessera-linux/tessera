//! Batched mapping and forgetting for the shared title memory (`docs/research/31`, step A; ABI in
//! `docs/research/32-pool-abi.md`), the pool epoch and the counters.
//!
//! [`Pool::map_batch`] applies a list of [`MapRequest`] with `MAP_FIXED` over ranges the caller owns. Every
//! request is checked before the first `mmap`; if an `mmap` fails the slots the batch changed are put back.
//! [`Pool::forget_ranges`] is `Restore::Forget` for a list of ranges and touches no address space.

use super::*;
use std::collections::HashSet;
use std::time::Instant;
use tessera_proto::native::fail;

pub(crate) const FAIL_BAD_ARGUMENT: u32 = fail::BAD_ARGUMENT;

/// One run of a batch: `pages[i]` of `class` shows at slot `address / 64 KiB + i`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapRequest {
    /// The class of the pages.
    pub class: PageClass,
    /// The pages, in slot order. At least one.
    pub pages: Vec<PageIndex>,
    /// The title address of the first slot (64 KiB aligned, non-null).
    pub address: u64,
}

/// Why a batch or forget call failed.
#[derive(Debug)]
pub struct BatchError {
    /// The request or range at fault, when one is.
    pub index: Option<usize>,
    /// A [`tessera_proto::native::fail`] code.
    pub reason: u32,
    /// The pool's own error.
    pub error: PoolError,
    /// A restoring `mmap` failed too: some slots of the batch show anonymous memory.
    pub rollback_failed: bool,
}

/// Counters kept under the state lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolCounters {
    /// Rises by one for every call that changed at least one slot.
    pub epoch: u64,
    /// `map_batch` calls that succeeded.
    pub map_batch_calls: u64,
    /// Requests applied by them.
    pub map_batch_entries: u64,
    /// `forget_ranges` calls that succeeded plus `unmap` calls with [`Restore::Forget`].
    pub forget_calls: u64,
    /// Slots forgotten by `forget_ranges`.
    pub slots_forgotten: u64,
    /// Nanoseconds inside map calls (failed calls too).
    pub map_ns: u64,
    /// Nanoseconds inside forget calls.
    pub forget_ns: u64,
    /// Failed calls by reason code (index 0 stays 0).
    pub failures: [u64; fail::COUNT],
}

/// Everything `POOL_STATS` reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolSnapshot {
    /// The counters above.
    pub counters: PoolCounters,
    /// The older counters.
    pub stats: PoolStats,
    /// Bytes of class S chunks made.
    pub shmem_bytes: u64,
    /// Bytes of class V chunks made.
    pub vram_bytes: u64,
    /// Pages allocated, class S and class V.
    pub pages_allocated: [u64; 2],
    /// Slots that show a page.
    pub mapped_slots: u64,
}

/// The reason code of a pool error.
pub(crate) fn reason_of(e: &PoolError) -> u32 {
    match e {
        PoolError::NoSuchClass(_) => fail::NO_CLASS,
        PoolError::PageOutOfRange { .. } => fail::PAGE_RANGE,
        PoolError::NotAllocated { .. } => fail::NOT_ALLOCATED,
        PoolError::OutsideMirror { .. } | PoolError::NoMirror => fail::OUTSIDE_MIRROR,
        PoolError::Mmap { .. } => fail::MMAP,
        PoolError::BadAddress(_) | PoolError::EmptyRange | PoolError::Unmapped(_) | PoolError::StillMapped { .. } => fail::BAD_ARGUMENT,
        _ => fail::OTHER,
    }
}

fn bad(index: Option<usize>, error: PoolError) -> BatchError {
    BatchError { index, reason: reason_of(&error), error, rollback_failed: false }
}

impl State {
    /// Checks one run the way `map_pages` does. Returns whether it lies inside the mirror.
    fn check_run(&self, class: PageClass, pages: &[PageIndex], base: u64) -> Result<bool, PoolError> {
        if base == 0 || !base.is_multiple_of(PAGE) {
            return Err(PoolError::BadAddress(base));
        }
        if pages.is_empty() {
            return Err(PoolError::EmptyRange);
        }
        let len = pages.len() as u64 * PAGE;
        if (base / PAGE).checked_add(pages.len() as u64).is_none_or(|e| e > SLOT_LIMIT) {
            return Err(PoolError::BadAddress(base));
        }
        let in_mirror = match self.mirror_span {
            Some((mb, ms)) if base >= mb && len <= ms && base - mb <= ms - len => true,
            Some((mb, ms)) if base < mb + ms && base + len > mb => return Err(PoolError::OutsideMirror { address: base, len }),
            _ => false,
        };
        let c = self.classes[class.index()].as_ref().ok_or(PoolError::NoSuchClass(class))?;
        for p in pages {
            if p.0 >= c.pages {
                return Err(PoolError::PageOutOfRange { class, page: p.0, pages: c.pages });
            }
            if !c.allocated[p.0 as usize] {
                return Err(PoolError::NotAllocated { class, page: p.0 });
            }
        }
        Ok(in_mirror)
    }

    /// The mapping of one pool page at one slot (a run of one). The chunk exists because the page is allocated.
    ///
    /// # Safety
    /// The slot is address space the caller owns.
    unsafe fn mmap_page(&self, class: PageClass, page: PageIndex, slot: u64) -> Result<(), PoolError> {
        let c = self.classes[class.index()].as_ref().expect("a mapped page has a class");
        let chunk = c.chunks[(page.0 / c.chunk_pages) as usize].as_ref().expect("a mapped page has a chunk");
        let off = (page.0 % c.chunk_pages) as u64 * PAGE;
        // SAFETY: as the contract says; the descriptor is a live dma-buf and the offset lies inside it.
        let r = unsafe { libc::mmap((slot * PAGE) as *mut _, PAGE as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_FIXED, chunk.fd.as_raw_fd(), off as libc::off_t) };
        if r == libc::MAP_FAILED {
            return Err(PoolError::Mmap { address: slot * PAGE, source: std::io::Error::last_os_error() });
        }
        Ok(())
    }

    /// Puts every slot of `journal` back to what it showed first (the journal holds the first value of each slot, in the
    /// order they were first touched). Returns true if a restoring `mmap` failed.
    ///
    /// `failed_run` is the slot range of the run whose `mmap` failed: a slot of it that showed nothing of the pool is left
    /// alone, because the failed call may not have touched it.
    ///
    /// # Safety
    /// The slots are address space the caller owns.
    unsafe fn rollback(&mut self, journal: &[(u64, Option<(PageClass, PageIndex)>)], failed_run: std::ops::Range<u64>) -> bool {
        let mut failed = false;
        let mut anon_start: Option<u64> = None;
        let mut anon_end = 0u64;
        // Restores a coalesced stretch of anonymous memory.
        let flush_anon = |start: &mut Option<u64>, end: u64, failed: &mut bool| {
            if let Some(s) = start.take() {
                // SAFETY: the stretch lies inside the caller's slots.
                let r = unsafe { libc::mmap((s * PAGE) as *mut _, ((end - s) * PAGE) as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED | libc::MAP_NORESERVE, -1, 0) };
                if r == libc::MAP_FAILED {
                    *failed = true;
                }
            }
        };
        let mut sorted: Vec<&(u64, Option<(PageClass, PageIndex)>)> = journal.iter().collect();
        sorted.sort_by_key(|e| e.0);
        for &&(slot, old) in &sorted {
            let now = self.table.get(slot);
            if let Some((c, p)) = now
                && let Some(cd) = self.classes[c.index()].as_mut()
            {
                cd.remove_slot(p.0, slot);
            }
            self.table.set(slot, old);
            match old {
                Some((c, p)) => {
                    flush_anon(&mut anon_start, anon_end, &mut failed);
                    // SAFETY: as above.
                    if unsafe { self.mmap_page(c, p, slot) }.is_err() {
                        failed = true;
                    }
                    if let Some(cd) = self.classes[c.index()].as_mut() {
                        cd.add_slot(p.0, slot);
                    }
                }
                None => {
                    if failed_run.contains(&slot) && now.is_none() {
                        flush_anon(&mut anon_start, anon_end, &mut failed);
                        continue;
                    }
                    match anon_start {
                        Some(_) if anon_end == slot => anon_end = slot + 1,
                        _ => {
                            flush_anon(&mut anon_start, anon_end, &mut failed);
                            anon_start = Some(slot);
                            anon_end = slot + 1;
                        }
                    }
                }
            }
        }
        flush_anon(&mut anon_start, anon_end, &mut failed);
        failed
    }

    /// `Pool::map_batch` on the locked state, with the counters.
    ///
    /// # Safety
    /// As [`Pool::map_batch`].
    pub(crate) unsafe fn map_batch(&mut self, reqs: &[MapRequest]) -> Result<u64, BatchError> {
        let t = Instant::now();
        // SAFETY: the caller's guarantee is passed on.
        let r = unsafe { self.apply_batch(reqs) };
        if let Some(m) = self.mirror.as_mut()
            && (r.is_ok() || (!m.shared && r.as_ref().is_err_and(|e| e.rollback_failed)))
        {
            m.note_cpu_mapping_changes(reqs.iter().map(|r| r.address / PAGE..r.address / PAGE + r.pages.len() as u64));
        }
        match &r {
            Ok(_) => {
                self.counters.epoch += 1;
                self.counters.map_batch_calls += 1;
                self.counters.map_batch_entries += reqs.len() as u64;
            }
            Err(e) => self.counters.failures[e.reason as usize] += 1,
        }
        self.counters.map_ns += t.elapsed().as_nanos() as u64;
        r
    }

    /// `Pool::forget_ranges` on the locked state, with the counters.
    pub(crate) fn forget_ranges(&mut self, ranges: &[(u64, u32)]) -> Result<u64, BatchError> {
        let t = Instant::now();
        for (i, &(address, count)) in ranges.iter().enumerate() {
            if address == 0 || !address.is_multiple_of(PAGE) || count == 0 || (address / PAGE).saturating_add(count as u64) > SLOT_LIMIT {
                let e = bad(Some(i), PoolError::BadAddress(address));
                self.counters.failures[e.reason as usize] += 1;
                self.counters.forget_ns += t.elapsed().as_nanos() as u64;
                return Err(e);
            }
        }
        let mut forgotten = 0u64;
        for &(address, count) in ranges {
            // SAFETY: `Restore::Forget` touches no address space.
            forgotten += u64::from(unsafe { Pool::unmap_locked(self, address / PAGE, count as u64, Restore::Forget) }.expect("forgetting makes no system call"));
        }
        if forgotten > 0 {
            self.counters.epoch += 1;
        }
        self.counters.forget_calls += 1;
        self.counters.slots_forgotten += forgotten;
        self.counters.forget_ns += t.elapsed().as_nanos() as u64;
        Ok(forgotten)
    }

    /// `Pool::unmap` on the locked state (arguments already checked), with the counters.
    ///
    /// # Safety
    /// As [`Pool::unmap`].
    pub(crate) unsafe fn unmap_counted(&mut self, first_slot: u64, count: u64, restore: Restore) -> Result<u32, PoolError> {
        let t = Instant::now();
        // SAFETY: the caller's guarantee is passed on.
        let r = unsafe { Pool::unmap_locked(self, first_slot, count, restore) };
        if matches!(r, Ok(n) if n > 0) {
            self.counters.epoch += 1;
        }
        if restore == Restore::Forget {
            self.counters.forget_calls += 1;
            self.counters.forget_ns += t.elapsed().as_nanos() as u64;
        }
        r
    }

    /// `Pool::map_pages` on the locked state, with the counters. A call that mapped a prefix and then failed still
    /// changed slots, so the epoch rises.
    ///
    /// # Safety
    /// As [`Pool::map_pages`].
    pub(crate) unsafe fn map_pages_counted(&mut self, class: PageClass, pages: &[PageIndex], address: *mut u8) -> Result<(), PoolError> {
        let t = Instant::now();
        let before = self.stats.pages_mapped;
        // SAFETY: the caller's guarantee is passed on.
        let r = unsafe { Pool::map_pages_in(self, class, pages, address) };
        if self.stats.pages_mapped != before {
            self.counters.epoch += 1;
        }
        if let Err(e) = &r {
            self.counters.failures[reason_of(e) as usize] += 1;
        }
        self.counters.map_ns += t.elapsed().as_nanos() as u64;
        r
    }

    /// # Safety
    /// Every request's slots are address space the caller owns.
    unsafe fn apply_batch(&mut self, reqs: &[MapRequest]) -> Result<u64, BatchError> {
        // Phase 1: validate everything. Nothing has changed if this fails.
        let mut inside = Vec::with_capacity(reqs.len());
        for (i, r) in reqs.iter().enumerate() {
            inside.push(self.check_run(r.class, &r.pages, r.address).map_err(|e| bad(Some(i), e))?);
        }
        // Phase 2: apply, with a journal of the first value of every slot touched.
        let pending0 = self.mirror.as_ref().map_or(0, Mirror::pending);
        let stats0 = self.stats;
        let mut journal: Vec<(u64, Option<(PageClass, PageIndex)>)> = Vec::new();
        let mut touched: HashSet<u64> = HashSet::new();
        let mut total = 0u64;
        for (n, r) in reqs.iter().enumerate() {
            let base = r.address;
            let pages = &r.pages;
            let mut i = 0;
            while i < pages.len() {
                let c = self.classes[r.class.index()].as_ref().unwrap();
                let mut j = i + 1;
                while j < pages.len() && pages[j].0 == pages[j - 1].0 + 1 && !pages[j].0.is_multiple_of(c.chunk_pages) {
                    j += 1;
                }
                let at = base + i as u64 * PAGE;
                let first_slot = at / PAGE;
                // Journal before the call: a failing `mmap` may already have taken the old mapping away.
                for k in 0..(j - i) as u64 {
                    let slot = first_slot + k;
                    if touched.insert(slot) {
                        journal.push((slot, self.table.get(slot)));
                    }
                }
                let chunk_no = (pages[i].0 / c.chunk_pages) as usize;
                let chunk = c.chunks[chunk_no].as_ref().expect("an allocated page lies in a created chunk");
                let in_chunk = (pages[i].0 % c.chunk_pages) as u64 * PAGE;
                // SAFETY: the caller owns the range; the descriptor is a live dma-buf of this chunk and the offset and
                // length lie inside it (the run stays inside one chunk).
                let m = unsafe { libc::mmap(at as *mut _, (j - i) * PAGE as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_FIXED, chunk.fd.as_raw_fd(), in_chunk as libc::off_t) };
                if m == libc::MAP_FAILED {
                    let error = PoolError::Mmap { address: at, source: std::io::Error::last_os_error() };
                    // SAFETY: the caller's guarantee covers every slot of the journal.
                    let rollback_failed = unsafe { self.rollback(&journal, first_slot..first_slot + (j - i) as u64) };
                    if let Some(m) = self.mirror.as_mut() {
                        m.truncate_pending(pending0);
                        if m.shared {
                            // Rollback cannot recover the bytes of a replaced Wine mapping.
                            m.note_cpu_mapping_changes(journal.iter().filter(|(_, old)| old.is_none() || rollback_failed).map(|&(slot, _)| slot..slot + 1));
                        }
                    }
                    self.stats = stats0;
                    return Err(BatchError { index: Some(n), reason: fail::MMAP, error, rollback_failed });
                }
                let memory = chunk.memory;
                self.stats.map_calls += 1;
                let cp = c.chunk_pages;
                for (k, &page) in pages.iter().enumerate().take(j).skip(i) {
                    let slot = (base / PAGE) + k as u64;
                    if let Some((oc, op)) = self.table.set(slot, Some((r.class, page)))
                        && let Some(o) = self.classes[oc.index()].as_mut()
                    {
                        o.remove_slot(op.0, slot);
                    }
                    self.classes[r.class.index()].as_mut().unwrap().add_slot(page.0, slot);
                    if inside[n] {
                        let off = (page.0 % cp) as u64 * PAGE;
                        let m = self.mirror.as_mut().unwrap();
                        if m.opts.lazy {
                            m.note_map(slot * PAGE, Pool::bind_key(r.class, page), memory, off);
                        } else {
                            m.bind(slot * PAGE, memory, off);
                        }
                    }
                    self.stats.pages_mapped += 1;
                    total += 1;
                }
                i = j;
            }
        }
        Ok(total)
    }
}

impl Pool {
    /// Applies `reqs` in order, all or nothing (see the module documentation and `POOL_MAP_BATCH` in
    /// `docs/research/32-pool-abi.md`). Returns the pages mapped. On success the epoch rises by one; on failure the pool
    /// is as it was (tables, slot lists, queued binds, epoch); the address space is as it was except that a slot that
    /// showed no pool page before is anonymous read-write memory if the batch had already replaced it.
    ///
    /// // shortcut: the bytes the caller had at such a slot cannot be brought back. What would break: the caller's own
    /// bookkeeping of that range (Wine's view of it) then names memory that now reads as zeros.
    ///
    /// # Safety
    /// Every request's slots must be address space the caller owns and no one else is using (`MAP_FIXED`).
    pub unsafe fn map_batch(&self, reqs: &[MapRequest]) -> Result<u64, BatchError> {
        // SAFETY: the caller's guarantee is passed on.
        unsafe { self.lock().map_batch(reqs) }
    }

    /// Forgets the slots of each range `(address, slots)` without touching the address space (`Restore::Forget`),
    /// after checking every range. Returns how many slots showed a pool page. The epoch rises by one if that is not 0.
    pub fn forget_ranges(&self, ranges: &[(u64, u32)]) -> Result<u64, BatchError> {
        self.lock().forget_ranges(ranges)
    }

    /// The counters and the memory in use, read under one lock.
    pub fn snapshot(&self) -> PoolSnapshot {
        let st = self.lock();
        let mut snap = PoolSnapshot { counters: st.counters, stats: st.stats, mapped_slots: st.table.live(), ..Default::default() };
        for (k, c) in st.classes.iter().enumerate() {
            let Some(c) = c else { continue };
            let bytes: u64 = c.chunks.iter().enumerate().filter(|(_, ch)| ch.is_some()).map(|(n, _)| c.chunk_len(n as u32) as u64 * PAGE).sum();
            if k == PageClass::S.index() {
                snap.shmem_bytes = bytes;
            } else {
                snap.vram_bytes = bytes;
            }
            snap.pages_allocated[k] = c.allocated.iter().filter(|&&a| a).count() as u64;
        }
        snap
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    /// A state with one class S of `pages` pages backed by a memfd instead of Vulkan memory, no mirror, and an optional
    /// mirror range for the prevalidation. No Vulkan device is made.
    fn state(pages: u32, span: Option<(u64, u64)>) -> State {
        // SAFETY: plain system calls; the descriptor is owned by the chunk afterwards.
        let fd = unsafe {
            let fd = libc::memfd_create(c"tessera-pool-test".as_ptr(), 0);
            assert!(fd >= 0);
            assert_eq!(libc::ftruncate(fd, (pages as u64 * PAGE) as libc::off_t), 0);
            OwnedFd::from_raw_fd(fd)
        };
        let c = ClassData {
            chunk_pages: pages,
            pages,
            chunks: vec![Some(Chunk { buffer: vk::Buffer::null(), memory: vk::DeviceMemory::null(), fd })],
            free: FreeList::empty(pages),
            allocated: vec![true; pages as usize],
            mapped: vec![0; pages as usize],
            first_slot: vec![0; pages as usize],
            more_slots: HashMap::new(),
        };
        State { classes: [Some(c), None], table: PageTable::new(), mirror: None, mirror_fallback: None, mirror_span: span, stats: PoolStats::default(), counters: PoolCounters::default() }
    }

    fn req(pages: &[u32], address: u64) -> MapRequest {
        MapRequest { class: PageClass::S, pages: pages.iter().map(|&p| PageIndex(p)).collect(), address }
    }

    fn word(addr: u64) -> *mut u64 {
        addr as *mut u64
    }

    fn run(st: &mut State, reqs: &[MapRequest]) -> Result<u64, BatchError> {
        // SAFETY: the tests own the reserved areas.
        unsafe { st.map_batch(reqs) }
    }

    #[test]
    fn maps_a_batch_with_an_alias_in_it() {
        let area = reserve(16 * PAGE as usize).unwrap() as u64;
        let mut st = state(8, None);
        // Pages 3,1,2 at slot 0..3 (one mmap for 1,2), page 3 again at slot 5 (alias), page 0 at slot 4.
        let n = run(&mut st, &[req(&[3, 1, 2], area), req(&[0], area + 4 * PAGE), req(&[3], area + 5 * PAGE)]).unwrap();
        assert_eq!(n, 5);
        assert_eq!(st.counters.epoch, 1);
        // SAFETY: slots 0..6 are mapped read-write.
        unsafe {
            word(area).write(0xaaaa);
            assert_eq!(word(area + 5 * PAGE).read(), 0xaaaa, "page 3 shows at two addresses");
            word(area + PAGE).write(0xbbbb);
        }
        let c = st.classes[0].as_ref().unwrap();
        assert_eq!(c.mapped[3], 2);
        assert_eq!(c.mapped[1], 1);
        assert_eq!(st.table.get(area / PAGE + 2), Some((PageClass::S, PageIndex(2))));
        // A later entry of one batch wins on a slot both cover, and the page it replaced loses the slot.
        run(&mut st, &[req(&[4, 5], area + 8 * PAGE), req(&[6], area + 9 * PAGE)]).unwrap();
        let c = st.classes[0].as_ref().unwrap();
        assert_eq!((c.mapped[5], c.mapped[6]), (0, 1));
        assert_eq!(st.table.get(area / PAGE + 9), Some((PageClass::S, PageIndex(6))));
        assert_eq!(st.counters.epoch, 2);
        // SAFETY: the area came from `reserve`.
        unsafe { release(area as *mut u8, 16 * PAGE as usize).unwrap() };
    }

    #[test]
    fn prevalidation_changes_nothing() {
        let area = reserve(8 * PAGE as usize).unwrap() as u64;
        let mut st = state(4, Some((area, 4 * PAGE)));
        st.classes[0].as_mut().unwrap().allocated[2] = false;
        let ok = req(&[0], area);
        // Each bad entry comes after a good one: the good one must not be mapped.
        let cases: Vec<(MapRequest, u32)> = vec![
            (req(&[1], area + 1), fail::BAD_ARGUMENT),
            (req(&[1], 0), fail::BAD_ARGUMENT),
            (req(&[], area), fail::BAD_ARGUMENT),
            (req(&[9], area + PAGE), fail::PAGE_RANGE),
            (req(&[2], area + PAGE), fail::NOT_ALLOCATED),
            (req(&[1, 3], area + 3 * PAGE), fail::OUTSIDE_MIRROR),
            (MapRequest { class: PageClass::V, pages: vec![PageIndex(0)], address: area + PAGE }, fail::NO_CLASS),
            (req(&[1], (1 << 47) + PAGE), fail::BAD_ARGUMENT),
        ];
        for (n, (bad_req, code)) in cases.into_iter().enumerate() {
            let e = run(&mut st, &[ok.clone(), bad_req]).unwrap_err();
            assert_eq!((e.index, e.reason, e.rollback_failed), (Some(1), code, false), "case {n}");
            assert_eq!(st.table.live(), 0, "case {n}: the first entry must not be mapped");
            assert_eq!(st.stats, PoolStats::default(), "case {n}");
            assert_eq!(st.counters.epoch, 0, "case {n}");
        }
        assert_eq!(st.counters.failures[fail::BAD_ARGUMENT as usize], 4);
        // Outside the mirror entirely is fine.
        run(&mut st, &[req(&[1], area + 6 * PAGE)]).unwrap();
        // SAFETY: the area came from `reserve`.
        unsafe { release(area as *mut u8, 8 * PAGE as usize).unwrap() };
    }

    #[test]
    fn a_failing_mmap_rolls_the_batch_back() {
        let area = reserve(8 * PAGE as usize).unwrap() as u64;
        let mut st = state(8, None);
        // Slots 0..2 show pool pages 0 and 1 with data; slot 2 shows nothing of the pool.
        run(&mut st, &[req(&[0, 1], area)]).unwrap();
        // SAFETY: mapped read-write.
        unsafe {
            word(area).write(111);
            word(area + PAGE).write(222);
        }
        let epoch = st.counters.epoch;
        let stats = st.stats;
        // The last 64 KiB slot below 2^47 reaches past the 47-bit user limit by 4 KiB, so the kernel refuses it.
        let last = ((1u64 << 47) - PAGE, 1u64);
        // SAFETY: probing the kernel with a one-page mapping, undone below if it unexpectedly works.
        let probe = unsafe { libc::mmap(last.0 as *mut _, PAGE as usize, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE, -1, 0) };
        if probe != libc::MAP_FAILED {
            // SAFETY: undoing the probe.
            unsafe { libc::munmap(probe, PAGE as usize) };
            eprintln!("SKIP a_failing_mmap_rolls_the_batch_back: this kernel maps the last slot");
            unsafe { release(area as *mut u8, 8 * PAGE as usize).unwrap() };
            return;
        }
        let reqs = [req(&[5, 6], area), req(&[7], area + 2 * PAGE), req(&[1], area + 4 * PAGE), req(&[3], last.0)];
        let e = run(&mut st, &reqs).unwrap_err();
        assert_eq!((e.index, e.reason, e.rollback_failed), (Some(3), fail::MMAP, false));
        assert_eq!(st.counters.epoch, epoch, "a failed batch does not change the epoch");
        assert_eq!(st.stats, stats);
        assert_eq!(st.table.live(), 2);
        let c = st.classes[0].as_ref().unwrap();
        assert_eq!(c.mapped, vec![1, 1, 0, 0, 0, 0, 0, 0], "slot lists are back");
        assert_eq!(st.table.get(area / PAGE), Some((PageClass::S, PageIndex(0))));
        assert_eq!(st.table.get(area / PAGE + 2), None);
        // SAFETY: slots 0 and 1 are mapped read-write again; slot 2 is anonymous read-write after the rollback.
        unsafe {
            assert_eq!(word(area).read(), 111, "the old page is back at slot 0");
            assert_eq!(word(area + PAGE).read(), 222);
            word(area + 2 * PAGE).write(1);
            assert_eq!(word(area + 2 * PAGE).read(), 1);
        }
        // SAFETY: the area came from `reserve`.
        unsafe { release(area as *mut u8, 8 * PAGE as usize).unwrap() };
    }

    #[test]
    fn forget_touches_no_address_space() {
        let area = reserve(8 * PAGE as usize).unwrap() as u64;
        let mut st = state(4, None);
        run(&mut st, &[req(&[0, 1, 2], area)]).unwrap();
        // SAFETY: mapped read-write.
        unsafe { word(area).write(7) };
        let epoch = st.counters.epoch;
        // Forget slots 0..2 and an empty slot 5; the memory must stay mapped.
        assert_eq!(st.forget_ranges(&[(area, 2), (area + 5 * PAGE, 1)]).unwrap(), 2);
        let c = st.classes[0].as_ref().unwrap();
        assert_eq!((c.mapped[0], c.mapped[1], c.mapped[2]), (0, 0, 1));
        assert_eq!(st.table.live(), 1);
        // SAFETY: still the shared mapping, because forgetting did not replace it.
        assert_eq!(unsafe { word(area).read() }, 7);
        assert_eq!(st.table.get(area / PAGE + 2), Some((PageClass::S, PageIndex(2))));
        assert_eq!(st.counters.epoch, epoch + 1);
        assert_eq!((st.counters.forget_calls, st.counters.slots_forgotten), (1, 2));
        // Forgetting nothing does not move the epoch; a bad range anywhere in the list changes nothing.
        assert_eq!(st.forget_ranges(&[(area + 6 * PAGE, 1)]).unwrap(), 0);
        assert_eq!(st.counters.epoch, epoch + 1);
        let e = st.forget_ranges(&[(area + 2 * PAGE, 1), (area + 1, 1)]).unwrap_err();
        assert_eq!((e.index, e.reason), (Some(1), fail::BAD_ARGUMENT));
        assert_eq!(st.table.get(area / PAGE + 2), Some((PageClass::S, PageIndex(2))), "the valid first range was not applied");
        assert_eq!(st.forget_ranges(&[(area, 0)]).unwrap_err().index, Some(0));
        assert_eq!(st.counters.failures[fail::BAD_ARGUMENT as usize], 2);
        // SAFETY: the area came from `reserve`.
        unsafe { release(area as *mut u8, 8 * PAGE as usize).unwrap() };
    }

    #[test]
    fn epoch_rises_once_per_changing_call() {
        let area = reserve(8 * PAGE as usize).unwrap() as u64;
        let mut st = state(4, None);
        assert_eq!(st.counters.epoch, 0);
        run(&mut st, &[req(&[0, 1], area), req(&[2], area + 2 * PAGE)]).unwrap();
        assert_eq!(st.counters.epoch, 1, "one call, three slots, one step");
        // A rejected batch leaves the epoch alone.
        assert!(run(&mut st, &[req(&[9], area)]).is_err());
        assert_eq!(st.counters.epoch, 1);
        assert_eq!(st.counters.failures[fail::PAGE_RANGE as usize], 1);
        // The single-run map call steps it once.
        // SAFETY: the area is the test's.
        unsafe { st.map_pages_counted(PageClass::S, &[PageIndex(3)], (area + 4 * PAGE) as *mut u8) }.unwrap();
        assert_eq!(st.counters.epoch, 2);
        // An unmap that finds nothing mapped does not; one that unmaps does, once.
        // SAFETY: as above.
        assert_eq!(unsafe { st.unmap_counted((area + 6 * PAGE) / PAGE, 1, Restore::NoAccess) }.unwrap(), 0);
        assert_eq!(st.counters.epoch, 2);
        // SAFETY: as above.
        assert_eq!(unsafe { st.unmap_counted(area / PAGE, 5, Restore::NoAccess) }.unwrap(), 4);
        assert_eq!(st.counters.epoch, 3);
        assert_eq!(st.table.live(), 0);
        assert_eq!(st.counters.forget_calls, 0);
        // SAFETY: the area came from `reserve`.
        unsafe { release(area as *mut u8, 8 * PAGE as usize).unwrap() };
    }

    #[test]
    fn reasons_cover_the_errors() {
        assert_eq!(reason_of(&PoolError::EmptyRange), fail::BAD_ARGUMENT);
        assert_eq!(reason_of(&PoolError::NoMirror), fail::OUTSIDE_MIRROR);
        assert_eq!(reason_of(&PoolError::NoSparse), fail::OTHER);
        assert!((fail::OTHER as usize) < fail::COUNT);
    }
}
