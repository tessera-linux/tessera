//! The bridge against a fake pool. The fake models title memory: Wine's view bytes per page address, an overlay of pool
//! pages over addresses, and the pool's own page bytes, so a test can ask what the title would read.

use super::*;

const P: u64 = PAGE;
const A: u64 = 0x1_0000_0000;

#[test]
fn live_startup_reuses_one_dispatch_pool_and_device_with_the_requested_surface() {
    use tessera_proto::native::{self, LiveInitArgs, PoolCreateArgs, WindowMode, entry, status};
    use tessera_shim::{pool_link::PoolLink, unix::title_range};

    for mode in [WindowMode::Title, WindowMode::Own, WindowMode::Off] {
        let ((base, span), _) = title_range(900 << 30, None);
        let plan = pool_plan(1 << 30, Some(mode.live_flags()), None).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let mut link = PoolLink::new(Arc::new(move |code, block| {
            let mut calls = seen.lock().unwrap();
            calls.push(code);
            // SAFETY: the shim supplies an ABI block of the type named by `code` for this call.
            unsafe {
                match code {
                    entry::INIT => assert_eq!((*block.cast::<native::InitArgs>()).abi_version, native::ABI_VERSION),
                    entry::POOL_CREATE => {
                        let a = &*block.cast::<PoolCreateArgs>();
                        assert_ne!(a.flags & native::CREATE_SHARED_RENDERER_DEVICE, 0, "the pool needs the renderer's device");
                        assert_eq!(a.flags & native::CREATE_SURFACE != 0, mode != WindowMode::Off);
                        let end = a.mirror_base + a.mirror_span;
                        let copy_only = 0x2_0000;
                        assert!(copy_only < OVERLAY_RANGE.0);
                        assert!(a.mirror_base <= copy_only && copy_only + P <= end, "copy-only address is outside the mirror");
                        assert!(a.mirror_base <= base && base + span <= end, "the full live range must fit after late reservations");
                    }
                    entry::LIVE_INIT => {
                        let a = &mut *block.cast::<LiveInitArgs>();
                        assert_eq!((a.title_base, a.title_span), (base, span));
                        assert_eq!(a.flags, mode.live_flags() | native::LIVE_USE_POOL, "LIVE_INIT must reuse the existing pool and device");
                        a.device_name[..6].copy_from_slice(b"bridge");
                    }
                    _ => panic!("unexpected entry {code}"),
                }
            }
            status::OK
        }));
        link.create(&plan).unwrap();
        let live = link.clone().connect_live(base, span, mode.live_flags()).unwrap();
        assert_eq!(live.device_name(), "bridge");
        assert_eq!(*calls.lock().unwrap(), [entry::INIT, entry::POOL_CREATE, entry::LIVE_INIT]);
    }
}

#[test]
fn live_mirror_includes_the_page_rounded_range_override() {
    let plan = pool_plan(1 << 30, Some(0), Some("0x20000000000:0x10001")).unwrap();
    assert_eq!(plan.mirror_base + plan.mirror_span, 0x20000020000);
}

#[derive(Default)]
struct World {
    wine: HashMap<u64, Vec<u8>>,
    overlay: HashMap<u64, u32>,
    pool: HashMap<u32, Vec<u8>>,
    mapped: HashSet<u64>,
    next: u32,
    allocs: HashMap<u32, u32>,
    calls: Vec<String>,
    maps: Vec<Vec<MapRun>>,
    forgets: Vec<Vec<ForgetRange>>,
    fail_map: u32,
    fail_alloc: bool,
    reads: usize,
    /// After the n-th read, change one byte of the page at this address (a title thread writing in the window).
    race: Option<(usize, u64)>,
    mirror: Option<(u64, u64)>,
    /// The next batch fails after it replaced the views with anonymous (zero) memory.
    destructive: bool,
    /// The copy into the pool page and its read-back (`seed_write`, `seed_read`): calls made, and whether they fail.
    seed_writes: usize,
    seed_reads: usize,
    fail_seed_write: bool,
    fail_seed_read: bool,
    stats: Option<BackendStats>,
    /// The bytes of each section as the section view shows them (`section_map` answers only for these).
    sections: HashMap<usize, Vec<u8>>,
    fail_section_map: bool,
    section_maps: usize,
    section_unmaps: Vec<u64>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<World>>);

impl Fake {
    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }
    fn put_wine(&self, at: u64, pages: u64, fill: u8) {
        let mut w = self.world();
        for k in 0..pages {
            w.wine.insert(at + k * P, vec![fill.wrapping_add(k as u8); P as usize]);
        }
    }
    /// What the title reads at `at`.
    fn title_byte(&self, at: u64, off: usize) -> u8 {
        let w = self.world();
        match w.overlay.get(&at) {
            Some(p) => w.pool[p][off],
            None => w.wine[&at][off],
        }
    }
    fn title_write(&self, at: u64, off: usize, v: u8) {
        let mut w = self.world();
        match w.overlay.get(&at).copied() {
            Some(p) => w.pool.get_mut(&p).unwrap()[off] = v,
            None => w.wine.get_mut(&at).unwrap()[off] = v,
        }
    }
}

impl PoolBackend for Fake {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn mirror(&self) -> Option<(u64, u64)> {
        self.0.lock().unwrap().mirror
    }
    fn map_batch(&mut self, runs: &[MapRun]) -> Result<(), BackendError> {
        let mut w = self.0.lock().unwrap();
        w.maps.push(runs.to_vec());
        w.calls.push("map".into());
        if w.destructive {
            w.destructive = false;
            for r in runs {
                for k in 0..u64::from(r.pages) {
                    w.wine.insert(r.at + k * P, vec![0; P as usize]);
                }
            }
            return Err(BackendError { code: 6, destructive: true });
        }
        if w.fail_map > 0 {
            w.fail_map -= 1;
            return Err(BackendError::new(4));
        }
        for r in runs {
            for k in 0..u64::from(r.pages) {
                let page = r.first_page + k as u32;
                w.overlay.insert(r.at + k * P, page);
                w.mapped.insert(r.at + k * P);
                w.pool.entry(page).or_insert_with(|| vec![0; P as usize]);
            }
        }
        Ok(())
    }
    fn forget(&mut self, ranges: &[ForgetRange]) -> Result<(), BackendError> {
        let mut w = self.0.lock().unwrap();
        w.forgets.push(ranges.to_vec());
        w.calls.push("forget".into());
        for r in ranges {
            for k in 0..u64::from(r.pages) {
                w.mapped.remove(&(r.at + k * P));
            }
        }
        Ok(())
    }
    fn alloc_run(&mut self, pages: u32) -> Result<u32, BackendError> {
        let mut w = self.0.lock().unwrap();
        w.calls.push("alloc".into());
        if w.fail_alloc {
            return Err(BackendError::new(0));
        }
        let first = w.next;
        w.next += pages;
        w.allocs.insert(first, pages);
        Ok(first)
    }
    fn free_run(&mut self, first: u32, pages: u32) -> Result<(), BackendError> {
        let mut w = self.0.lock().unwrap();
        w.calls.push("free".into());
        // The pool refuses while any page of the run is mapped.
        let busy = w.overlay.iter().any(|(a, p)| w.mapped.contains(a) && *p >= first && *p < first + pages);
        if busy {
            return Err(BackendError::new(0));
        }
        w.allocs.remove(&first);
        Ok(())
    }
    fn stats(&mut self) -> Option<BackendStats> {
        self.0.lock().unwrap().stats
    }
    fn seed_write(&mut self, at: u64, data: &[u8]) -> bool {
        {
            let mut w = self.0.lock().unwrap();
            w.seed_writes += 1;
            if w.fail_seed_write {
                return false;
            }
        }
        self.write(at, data)
    }
    fn seed_read(&mut self, at: u64, out: &mut [u8]) -> bool {
        {
            let mut w = self.0.lock().unwrap();
            w.seed_reads += 1;
            if w.fail_seed_read {
                return false;
            }
        }
        self.read(at, out)
    }
    fn section_map(&mut self, section: usize, _bytes: u64) -> Option<u64> {
        let mut w = self.0.lock().unwrap();
        w.section_maps += 1;
        (!w.fail_section_map && w.sections.contains_key(&section)).then_some((section as u64) << 40)
    }
    fn section_unmap(&mut self, base: u64) {
        self.0.lock().unwrap().section_unmaps.push(base);
    }
    fn section_read(&mut self, base: u64, off: u64, out: &mut [u8]) -> bool {
        let w = self.0.lock().unwrap();
        let Some(b) = w.sections.get(&((base >> 40) as usize)) else { return false };
        let off = off as usize;
        match b.get(off..off + out.len()) {
            Some(src) => {
                out.copy_from_slice(src);
                true
            }
            None => false,
        }
    }
    fn read(&mut self, at: u64, out: &mut [u8]) -> bool {
        let mut w = self.0.lock().unwrap();
        w.reads += 1;
        let base = at & !(P - 1);
        let off = (at - base) as usize;
        let bytes = match w.overlay.get(&base) {
            Some(p) => w.pool[p].clone(),
            None => match w.wine.get(&base) {
                Some(b) => b.clone(),
                None => return false,
            },
        };
        out.copy_from_slice(&bytes[off..off + out.len()]);
        if let Some((n, addr)) = w.race
            && w.reads == n
        {
            w.wine.get_mut(&addr).unwrap()[3] ^= 0xff;
            w.race = None;
        }
        true
    }
    fn write(&mut self, at: u64, data: &[u8]) -> bool {
        let mut w = self.0.lock().unwrap();
        let base = at & !(P - 1);
        let off = (at - base) as usize;
        match w.overlay.get(&base).copied() {
            Some(p) => w.pool.get_mut(&p).unwrap()[off..off + data.len()].copy_from_slice(data),
            None => match w.wine.get_mut(&base) {
                Some(b) => b[off..off + data.len()].copy_from_slice(data),
                None => return false,
            },
        }
        true
    }
}

fn bridge() -> (Bridge, Fake) {
    let f = Fake::default();
    (Bridge::new(Box::new(f.clone())), f)
}

fn item(at: u64, pages: u64, section: usize, page: u64) -> ViewItem {
    ViewItem { at, len: pages * P, section, offset: page * P }
}

/// A placeholder reservation of `pages` at `at`, as `XMemVirtualAlloc` with 64 KiB pages makes it.
fn placeholder(b: &mut Bridge, at: u64, pages: u64) {
    b.placeholder(at, pages * P);
}

#[test]
fn an_alias_in_one_batch_is_one_call_and_both_addresses_show_the_same_page() {
    let (mut b, f) = bridge();
    b.section(7, 4 * P);
    placeholder(&mut b, A, 16);
    f.put_wine(A, 2, 0x10);
    f.put_wine(A + 8 * P, 2, 0x10);
    b.views(&[item(A, 2, 7, 0), item(A + 8 * P, 2, 7, 0)]);
    assert_eq!(f.world().maps.len(), 1, "one batch call");
    assert_eq!(f.world().maps[0].len(), 2);
    let m = f.world().maps[0].clone();
    assert_eq!(m[0].first_page, m[1].first_page, "the same pool pages");
    // The section's bytes were copied once (two pages), from the first address.
    assert_eq!(b.counters.seeded_pages.load(Relaxed), 2);
    assert_eq!(f.title_byte(A, 100), 0x10);
    assert_eq!(f.title_byte(A + 8 * P + P, 100), 0x11);
    f.title_write(A, 5, 0x77);
    assert_eq!(f.title_byte(A + 8 * P, 5), 0x77, "one page at two addresses");
    assert_eq!(b.counters.overlays.load(Relaxed), 2);
    assert_eq!(b.counters.bytes_pool.load(Relaxed), 4 * P);
    assert_eq!(b.counters.bytes_wine.load(Relaxed), 0);
    assert_eq!(b.counters.mismatches(), 0);
    assert!(b.is_seeded(7, 0) && b.is_seeded(7, 1) && !b.is_seeded(7, 2));
}

#[test]
fn a_failed_batch_leaves_no_partial_state() {
    let (mut b, f) = bridge();
    b.section(1, 8 * P);
    placeholder(&mut b, A, 8);
    f.put_wine(A, 8, 1);
    f.world().fail_map = 1;
    b.views(&[item(A, 2, 1, 0), item(A + 4 * P, 2, 1, 2)]);
    // Nothing is recorded as shown, nothing is seeded, the reservation record is as before.
    assert_eq!(b.state_at(A), Some(State::Placeholder));
    assert_eq!(b.state_at(A + 4 * P), Some(State::Placeholder));
    assert!(!b.is_seeded(1, 0) && !b.is_seeded(1, 2));
    assert_eq!(b.view_records(), vec![(A, 2 * P, false), (A + 4 * P, 2 * P, false)]);
    assert_eq!(b.counters.overlays.load(Relaxed), 0);
    assert_eq!(b.counters.failed_by(Why::NotAllocated), 2);
    assert_eq!(b.counters.bytes_wine.load(Relaxed), 4 * P);
    assert_eq!(b.counters.bytes_pool.load(Relaxed), 0);
    assert_eq!(b.counters.batches_failed.load(Relaxed), 1);
    // The title still reads Wine's bytes, and a later unmapping forgets nothing.
    assert_eq!(f.title_byte(A, 0), 1);
    b.unmapping(A, 2 * P);
    assert!(f.world().forgets.is_empty());
    assert_eq!(b.view_records(), vec![(A + 4 * P, 2 * P, false)]);
    // The same views then work and copy the bytes as they are now.
    f.title_write(A, 9, 0x42);
    b.views(&[item(A, 2, 1, 0)]);
    assert_eq!(f.title_byte(A, 9), 0x42);
    assert_eq!(b.counters.overlays.load(Relaxed), 1);
}

#[test]
fn release_with_size_zero_forgets_every_view_through_the_recorded_extent() {
    let (mut b, f) = bridge();
    b.section(1, 8 * P);
    placeholder(&mut b, A, 16);
    f.put_wine(A + 2 * P, 2, 5);
    f.put_wine(A + 9 * P, 1, 6);
    b.views(&[item(A + 2 * P, 2, 1, 0)]);
    b.views(&[item(A + 9 * P, 1, 1, 4)]);
    assert_eq!(b.counters.bytes_pool.load(Relaxed), 3 * P);
    b.freed(A, 0);
    let forgets = f.world().forgets.clone();
    assert_eq!(forgets.len(), 1);
    let mut got: Vec<(u64, u32)> = forgets[0].iter().map(|r| (r.at, r.pages)).collect();
    got.sort();
    assert_eq!(got, vec![(A + 2 * P, 2), (A + 9 * P, 1)]);
    assert!(b.view_records().is_empty());
    assert_eq!(b.counters.bytes_pool.load(Relaxed), 0);
    assert_eq!(b.state_at(A), None);
    // A second release names no reservation.
    b.freed(A, 0);
    assert_eq!(b.counters.unknown_release.load(Relaxed), 1);
    // The address range can be reserved again.
    placeholder(&mut b, A + 4 * P, 2);
    assert_eq!(b.state_at(A + 4 * P), Some(State::Placeholder));
}

#[test]
fn a_placeholder_is_split_shown_unmapped_and_shown_again_larger() {
    let (mut b, f) = bridge();
    b.section(2, 8 * P);
    placeholder(&mut b, A, 8);
    f.put_wine(A + 2 * P, 2, 0x20);
    b.views(&[item(A + 2 * P, 1, 2, 0)]);
    // The HLE of `change`: unmapping notice, the system calls, a placeholder notice, then a bigger view.
    b.unmapping(A + 2 * P, P);
    assert_eq!(f.world().forgets.len(), 1);
    b.placeholder(A + 2 * P, P);
    assert_eq!(b.counters.placeholder_mismatch.load(Relaxed), 0);
    b.views(&[item(A + 2 * P, 2, 2, 0)]);
    // Page 0 of the section was seeded already: the second overlay copies nothing new for it, only page 1.
    assert_eq!(b.counters.seeded_pages.load(Relaxed), 2);
    assert_eq!(b.view_records(), vec![(A + 2 * P, 2 * P, true)]);
    // Part of the larger view is unmapped (the HLE announces a split, then the unmapping of the whole view, then remaps the rest).
    b.unmapping(A + 2 * P, 2 * P);
    b.placeholder(A + 2 * P, 2 * P);
    b.views(&[item(A + 2 * P, 1, 2, 0)]);
    assert_eq!(b.view_records(), vec![(A + 2 * P, P, true)]);
    assert_eq!(b.counters.bytes_pool.load(Relaxed), P);
    assert_eq!(b.state_at(A + 3 * P), Some(State::Placeholder));
    // The bytes the title wrote while page 0 was on the pool survive the remap.
    assert_eq!(f.title_byte(A + 2 * P, 0), 0x20);
}

#[test]
fn partial_unmapping_trims_the_view_record() {
    let (mut b, f) = bridge();
    b.section(2, 8 * P);
    placeholder(&mut b, A, 8);
    f.put_wine(A, 4, 1);
    b.views(&[item(A, 4, 2, 0)]);
    b.unmapping(A + P, P);
    assert_eq!(b.view_records(), vec![(A, P, true), (A + 2 * P, 2 * P, true)]);
    assert_eq!(b.counters.bytes_pool.load(Relaxed), 3 * P);
    assert_eq!(f.world().forgets[0].iter().map(|r| (r.at, r.pages)).collect::<Vec<_>>(), vec![(A + P, 1)]);
}

#[test]
fn a_section_gone_while_a_view_is_shown_forgets_before_it_frees() {
    let (mut b, f) = bridge();
    b.section(3, 4 * P);
    placeholder(&mut b, A, 4);
    f.put_wine(A, 2, 3);
    b.views(&[item(A, 2, 3, 0)]);
    b.section_gone(3);
    let calls = f.world().calls.clone();
    let (fi, fr) = (calls.iter().position(|c| c == "forget").unwrap(), calls.iter().position(|c| c == "free").unwrap());
    assert!(fi < fr, "forget, then free: {calls:?}");
    assert!(f.world().allocs.is_empty(), "the run went back");
    assert_eq!(b.counters.gone_with_views.load(Relaxed), 1);
    assert!(b.view_records().is_empty());
    // The later unmapping of that range forgets nothing a second time.
    b.unmapping(A, 2 * P);
    assert_eq!(f.world().forgets.len(), 1);
    // And a view of the closed section stays on Wine.
    b.views(&[item(A, 1, 3, 0)]);
    assert_eq!(b.counters.failed_by(Why::UnknownSection), 1);
}

#[test]
fn views_that_cannot_be_overlaid_are_counted_by_reason_and_stay_on_wine() {
    let (mut b, f) = bridge();
    b.section(1, 2 * P);
    placeholder(&mut b, A, 8);
    f.put_wine(A, 8, 0);
    b.views(&[
        item(A, 3, 1, 0),              // beyond the section
        item(A, 1, 99, 0),             // unknown section
        ViewItem { at: A + 4 * P + 4096, len: P, section: 1, offset: 0 }, // unaligned
        item(A + 6 * P, 1, 1, 0),      // fine
        item(A + 6 * P, 1, 1, 1),      // the placeholder there is a view already
    ]);
    let c = &b.counters;
    assert_eq!(c.failed_by(Why::BeyondSection), 1);
    assert_eq!(c.failed_by(Why::UnknownSection), 1);
    assert_eq!(c.failed_by(Why::Unaligned), 1);
    assert_eq!(c.failed_by(Why::NotPlaceholder), 1);
    assert_eq!(c.overlays.load(Relaxed), 1);
    // A section whose pool pages could not be had keeps its views on Wine.
    f.world().fail_alloc = true;
    b.section(5, 2 * P);
    b.views(&[item(A + 2 * P, 1, 5, 0)]);
    assert_eq!(b.counters.sections_failed.load(Relaxed), 1);
    assert_eq!(b.counters.failed_by(Why::UnknownSection), 2);
}

#[test]
fn the_stub_backend_counts_everything_under_no_backend() {
    let mut b = Bridge::new(Box::new(NotWired));
    b.section(1, 2 * P);
    placeholder(&mut b, A, 2);
    b.views(&[item(A, 2, 1, 0)]);
    assert_eq!(b.counters.failed_by(Why::UnknownSection) + b.counters.failed_by(Why::NoBackend), 1);
    assert_eq!(b.counters.overlays.load(Relaxed), 0);
    assert_eq!(b.counters.bytes_wine.load(Relaxed), 2 * P);
}

#[test]
fn a_write_during_the_copy_window_is_counted() {
    let (mut b, f) = bridge();
    b.section(1, 2 * P);
    placeholder(&mut b, A, 2);
    f.put_wine(A, 1, 0);
    // The first read of the page is read 1; the title writes after it.
    f.world().race = Some((1, A));
    b.views(&[item(A, 1, 1, 0)]);
    assert_eq!(b.counters.mismatch_race.load(Relaxed), 1);
    // The lost write also shows after the copy: the pool page holds the older bytes.
    assert_eq!(b.counters.mismatch_copy(), 1);
    assert_eq!(b.counters.copy_differs.load(Relaxed), 1, "the copy worked; the page differs");
}

#[test]
fn commit_decommit_and_kernel_writes() {
    let (mut b, f) = bridge();
    b.section(1, 4 * P);
    b.allocated(A, 8 * P);
    assert_eq!(b.state_at(A), Some(State::Committed));
    // `XMemVirtualAlloc` of a placeholder reports both `allocated` and `placeholder`.
    b.allocated(A + 16 * P, 4 * P);
    b.placeholder(A + 16 * P, 4 * P);
    assert_eq!(b.state_at(A + 16 * P), Some(State::Placeholder));
    f.put_wine(A + 16 * P, 2, 8);
    b.views(&[item(A + 16 * P, 2, 1, 0)]);
    b.kernel_write(A + 16 * P + 100, 10, None);
    b.kernel_write(A, 10, None);
    assert_eq!(b.counters.kernel_writes_on_pool.load(Relaxed), 1);
    // A decommit over the view forgets it.
    b.freed(A + 16 * P, 2 * P);
    assert_eq!(f.world().forgets.len(), 1);
    assert_eq!(b.state_at(A + 16 * P), Some(State::Reserved));
    assert_eq!(b.counters.freed_with_size.load(Relaxed), 1);
}

/// The global entry points: views queue while a mapping change is held and go in one batch at its end; any other notice applies
/// them first. Serialised, because the global bridge is one per process.
#[test]
fn the_mapping_change_guard_batches_the_views_of_a_thread() {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (b, f) = bridge();
    install(b);
    MODE.store(2, Relaxed);
    n_section(1, 8 * P);
    n_placeholder(A as usize, (8 * P) as usize);
    f.put_wine(A, 8, 0);
    begin_change();
    n_view(A as usize, P as usize, 1, 0);
    n_view((A + 2 * P) as usize, P as usize, 1, P);
    assert!(f.world().maps.is_empty(), "queued");
    // A nested guard does not flush.
    begin_change();
    end_change();
    assert!(f.world().maps.is_empty());
    end_change();
    assert_eq!(f.world().maps.len(), 1);
    assert_eq!(f.world().maps[0].len(), 2);
    // A view outside any guard goes at once.
    n_view((A + 4 * P) as usize, P as usize, 1, 2 * P);
    assert_eq!(f.world().maps.len(), 2);
    // Another notice applies what is queued first.
    begin_change();
    n_view((A + 6 * P) as usize, P as usize, 1, 3 * P);
    n_unmapping(A as usize, P as usize);
    assert_eq!(f.world().maps.len(), 3);
    end_change();
    assert_eq!(f.world().maps.len(), 3);
    let line = status_text();
    assert!(line.contains(" pool_xmem=1 ") && line.contains("pool_overlays=4"), "{line}");
    MODE.store(1, Relaxed);
    *BRIDGE.lock().unwrap() = None;
}

#[test]
fn the_link_backend_turns_library_reasons_into_codes() {
    use tessera_proto::native::{self, entry, status};
    let call: tessera_shim::pool_link::Call = Arc::new(|code, p| match code {
        entry::POOL_MAP_BATCH => {
            // SAFETY: the block of this entry.
            unsafe { (*p.cast::<native::PoolMapBatchArgs>()).reason = native::fail::OUTSIDE_MIRROR };
            status::BAD_ARGUMENT
        }
        entry::POOL_ALLOC => {
            // SAFETY: the block of this entry.
            unsafe { (*p.cast::<native::PoolAllocArgs>()).first_page = 12 };
            status::OK
        }
        _ => status::OK,
    });
    let mut be = LinkBackend::new(tessera_shim::pool_link::PoolLink::new(call), None);
    assert_eq!(be.alloc_run(2), Ok(12));
    assert_eq!(be.map_batch(&[MapRun { at: A, first_page: 12, pages: 2 }]), Err(BackendError::new(5)));
    assert_eq!(Why::of(BackendError::new(5)), Why::OutsideMirror);
    be.forget(&[ForgetRange { at: A, pages: 2 }]).unwrap();
}

#[test]
fn a_view_outside_the_mirror_is_never_sent() {
    let f = Fake::default();
    f.world().mirror = Some((A, 16 * P));
    let mut b = Bridge::new(Box::new(f.clone()));
    b.section(1, 8 * P);
    placeholder(&mut b, A, 32);
    f.put_wine(A, 32, 1);
    // Partly inside, wholly outside, wholly inside.
    b.views(&[item(A + 15 * P, 2, 1, 0), item(A + 20 * P, 1, 1, 0), item(A + 2 * P, 1, 1, 0)]);
    assert_eq!(f.world().maps.len(), 1);
    assert_eq!(f.world().maps[0].len(), 1);
    assert_eq!(b.counters.failed_by(Why::OutsideMirror), 2);
    assert_eq!(b.counters.refused_outside_mirror.load(Relaxed), 2);
    assert_eq!(b.state_at(A + 15 * P), Some(State::Placeholder));
}

#[test]
fn a_batch_that_fails_after_it_began_writes_back_the_pages_it_had_read() {
    let (mut b, f) = bridge();
    b.section(1, 4 * P);
    placeholder(&mut b, A, 8);
    f.put_wine(A, 2, 0x31);
    f.world().destructive = true;
    b.views(&[item(A, 2, 1, 0)]);
    assert_eq!(b.counters.batches_destructive.load(Relaxed), 1);
    assert_eq!(b.counters.destroyed_pages.load(Relaxed), 2);
    assert_eq!(b.counters.restored_pages.load(Relaxed), 2);
    assert_eq!(f.world().seed_writes, 0, "the restore uses write, not the direct copy");
    assert_eq!(f.title_byte(A, 7), 0x31, "the first-time pages came back");
    assert_eq!(f.title_byte(A + P, 7), 0x32);
    assert_eq!(b.counters.failed_by(Why::Mmap), 1);
    assert_eq!(b.state_at(A), Some(State::Placeholder));
}

#[test]
fn an_overlay_of_a_seeded_page_counts_and_notices_a_changed_section() {
    let (mut b, f) = bridge();
    b.section(1, 2 * P);
    placeholder(&mut b, A, 8);
    f.put_wine(A, 1, 0x40);
    b.views(&[item(A, 1, 1, 0)]);
    assert_eq!(b.counters.seeded_nonzero_pages.load(Relaxed), 1);
    b.unmapping(A, P);
    b.placeholder(A, P);
    // Wine's new view of the section shows the same bytes: nothing changed.
    f.world().overlay.clear();
    b.views(&[item(A, 1, 1, 0)]);
    assert_eq!(b.counters.reoverlay_pages.load(Relaxed), 1);
    assert_eq!(b.counters.reoverlay_checks.load(Relaxed), 1);
    assert_eq!(b.counters.section_changed.load(Relaxed), 0);
    // A DirectStorage page write changed the section while the page was unshown.
    b.unmapping(A, P);
    b.placeholder(A, P);
    f.world().overlay.clear();
    f.title_write(A, 2, 0x99); // Wine's view of the section
    b.views(&[item(A, 1, 1, 0)]);
    assert_eq!(b.counters.section_changed.load(Relaxed), 1, "bytes 0..64 changed");
    assert_eq!(b.counters.reoverlay_pages.load(Relaxed), 2);
    assert_eq!(b.counters.seeded_pages.load(Relaxed), 1, "nothing was copied again");
    // An all-zero page is counted apart.
    b.section(2, P);
    f.put_wine(A + 4 * P, 1, 0);
    f.world().wine.insert(A + 4 * P, vec![0; P as usize]);
    b.views(&[item(A + 4 * P, 1, 2, 0)]);
    assert_eq!(b.counters.seeded_zero_pages.load(Relaxed), 1);
}

#[test]
fn page_list_and_raw_writes_are_counted_apart() {
    let (mut b, f) = bridge();
    b.section(1, 2 * P);
    placeholder(&mut b, A, 4);
    f.put_wine(A, 1, 1);
    b.views(&[item(A, 1, 1, 0)]);
    b.kernel_write(A + 8, 100, Some(true));
    b.kernel_write(A + 8, 50, Some(false));
    b.kernel_write(A + 2 * P, 70, Some(true));
    b.kernel_write(A, 10, None);
    let c = &b.counters;
    assert_eq!((c.written_pages_calls.load(Relaxed), c.written_pages_bytes.load(Relaxed)), (2, 170));
    assert_eq!((c.written_raw_calls.load(Relaxed), c.written_raw_bytes.load(Relaxed)), (1, 50));
    assert_eq!(c.kw_calls.load(Relaxed), 1);
    assert_eq!((c.written_pages_on_pool_calls.load(Relaxed), c.written_pages_on_pool_bytes.load(Relaxed)), (1, 100));
    assert_eq!((c.written_raw_on_pool_calls.load(Relaxed), c.written_raw_on_pool_bytes.load(Relaxed)), (1, 50));
    assert_eq!(c.kernel_writes_on_pool.load(Relaxed), 3);
}

#[test]
fn a_failed_copy_write_is_counted_apart_and_the_sum_keeps_the_old_counter() {
    let (mut b, f) = bridge();
    b.section(1, 4 * P);
    placeholder(&mut b, A, 4);
    f.put_wine(A, 3, 0);
    f.world().fail_seed_write = true;
    b.views(&[item(A, 3, 1, 0)]);
    let c = &b.counters;
    assert_eq!(f.world().seed_writes, 3);
    assert_eq!(c.checks.load(Relaxed), 3);
    assert_eq!(c.copy_write_failed.load(Relaxed), 3);
    assert_eq!(c.copy_read_failed.load(Relaxed), 0);
    assert_eq!(c.copy_differs.load(Relaxed), 0);
    assert_eq!(c.mismatch_copy(), 3);
    assert_eq!(c.mismatches(), 3);
}

#[test]
fn a_failed_read_back_and_a_differing_page_are_counted_apart() {
    let (mut b, f) = bridge();
    b.section(1, 4 * P);
    placeholder(&mut b, A, 4);
    f.put_wine(A, 1, 0x20);
    f.world().fail_seed_read = true;
    b.views(&[item(A, 1, 1, 0)]);
    assert_eq!(b.counters.copy_read_failed.load(Relaxed), 1);
    assert_eq!(b.counters.copy_write_failed.load(Relaxed), 0);
    assert_eq!(b.counters.copy_differs.load(Relaxed), 0);
    // A write and a read that work, the page changed between the sum and the copy: only `copy_differs` moves.
    let (mut b, f) = bridge();
    b.section(1, 2 * P);
    placeholder(&mut b, A, 2);
    f.put_wine(A, 1, 0);
    f.world().race = Some((1, A));
    b.views(&[item(A, 1, 1, 0)]);
    assert_eq!(b.counters.copy_differs.load(Relaxed), 1);
    assert_eq!(b.counters.copy_write_failed.load(Relaxed) + b.counters.copy_read_failed.load(Relaxed), 0);
    assert_eq!(b.counters.mismatch_copy(), 1);
}

#[test]
fn a_clean_copy_moves_no_mismatch_counter_and_goes_through_the_copy_calls() {
    let (mut b, f) = bridge();
    b.section(1, 4 * P);
    placeholder(&mut b, A, 4);
    f.put_wine(A, 2, 0x40);
    b.views(&[item(A, 2, 1, 0)]);
    assert_eq!(f.world().seed_writes, 2);
    assert_eq!(f.world().seed_reads, 4, "head and tail of each page");
    assert_eq!(b.counters.mismatch_copy(), 0);
    assert_eq!(f.title_byte(A + P, 9), 0x41);
}

#[test]
fn the_status_line_prints_the_split_counters() {
    let (mut b, f) = bridge();
    b.section(1, 2 * P);
    placeholder(&mut b, A, 2);
    f.put_wine(A, 1, 0);
    f.world().fail_seed_write = true;
    b.views(&[item(A, 1, 1, 0)]);
    let _ = COUNTERS.set(b.counters.clone());
    // `COUNTERS` is process-wide and set once; only check the keys when this test's bridge won.
    if COUNTERS.get().is_some_and(|c| Arc::ptr_eq(c, &b.counters)) {
        let text = status_text();
        assert!(text.contains(" pool_mismatch_copy=1 pool_copy_write_failed=1 pool_copy_read_failed=0 pool_copy_differs=0 "), "{text}");
    }
}

#[test]
fn direct_copy_is_on_unless_the_switch_says_zero() {
    assert!(direct_copy_from(None));
    assert!(direct_copy_from(Some("1")));
    assert!(direct_copy_from(Some("")));
    assert!(!direct_copy_from(Some("0")));
    assert!(!direct_copy_from(Some(" 0 ")));
}

#[test]
fn a_failed_section_warns_with_its_size_and_the_pool_state_for_the_first_eight_only() {
    let line = section_failure_line(7, 1600, 300, Some(BackendStats { mapped_slots: 12, shmem_bytes: 4096, ..Default::default() }), BackendError::new(0));
    assert!(line.contains("section 7 (1600 pages, 100 MiB)"), "{line}");
    assert!(line.contains("holds 300 pages"), "{line}");
    assert!(line.contains("mapped_slots=12 shmem_bytes=4096"), "{line}");
    assert!(line.contains("backend code 0"), "{line}");
    assert!(section_failure_line(1, 1, 0, None, BackendError::new(0)).contains("stats unavailable"));
    // The bridge counts the failures and keeps the warn budget.
    let (mut b, f) = bridge();
    f.world().fail_alloc = true;
    for i in 0..12 {
        b.section(i, P);
    }
    assert_eq!(b.counters.sections_failed.load(Relaxed), 12);
    assert_eq!(b.section_warns, SECTION_WARNS);
}

/// A section of `pages` pages whose bytes are `fill + page index` per page, as the section view shows them.
fn put_section(f: &Fake, section: usize, pages: u64, fill: u8) {
    let mut v = Vec::new();
    for k in 0..pages {
        v.extend(std::iter::repeat_n(fill.wrapping_add(k as u8), P as usize));
    }
    f.world().sections.insert(section, v);
}

/// A bridge with section 1 of 4 pages shown at `A` (pages 0 and 1) and `A + 4 P` (pages 2 and 3, a second view).
fn shown_section() -> (Bridge, Fake) {
    let (mut b, f) = bridge();
    b.section(1, 4 * P);
    placeholder(&mut b, A, 8);
    f.put_wine(A, 2, 0x10);
    f.put_wine(A + 4 * P, 2, 0x12);
    put_section(&f, 1, 4, 0x10);
    b.views(&[item(A, 2, 1, 0), item(A + 4 * P, 2, 1, 2)]);
    (b, f)
}

#[test]
fn a_page_list_write_is_copied_from_the_section_to_the_title_address() {
    let (mut b, f) = shown_section();
    // DirectStorage wrote new bytes into the section only: bytes 100..200 of page 1.
    f.world().sections.get_mut(&1).unwrap()[(P as usize + 100)..(P as usize + 200)].fill(0xEE);
    b.kernel_write(A + P + 100, 100, Some(true));
    assert_eq!(f.title_byte(A + P, 99), 0x11, "outside the write: unchanged");
    assert_eq!(f.title_byte(A + P, 100), 0xEE);
    assert_eq!(f.title_byte(A + P, 199), 0xEE);
    assert_eq!(f.title_byte(A + P, 200), 0x11);
    let c = &b.counters;
    assert_eq!((c.pages_written_copied_calls.load(Relaxed), c.pages_written_copied_bytes.load(Relaxed)), (1, 100));
    assert_eq!(c.pages_written_copy_failed.load(Relaxed), 0);
    // The view is made once per section.
    b.kernel_write(A, 10, Some(true));
    assert_eq!(f.world().section_maps, 1);
}

#[test]
fn a_write_spanning_two_views_is_copied_from_each_section_offset() {
    let (mut b, f) = shown_section();
    {
        let mut w = f.world();
        let sec = w.sections.get_mut(&1).unwrap();
        sec[(2 * P as usize - 50)..(2 * P as usize)].fill(0xA1);
        sec[(2 * P as usize)..(2 * P as usize + 50)].fill(0xA2);
    }
    // The range crosses the end of the first view, the gap A+2P..A+4P (nothing shows it) and the start of the second view.
    b.kernel_write(A + 2 * P - 50, 2 * P + 100, Some(true));
    assert_eq!(f.title_byte(A + P, P as usize - 1), 0xA1);
    assert_eq!(f.title_byte(A + P, P as usize - 51), 0x11);
    assert_eq!(f.title_byte(A + 4 * P, 0), 0xA2);
    assert_eq!(f.title_byte(A + 4 * P, 49), 0xA2);
    assert_eq!(f.title_byte(A + 4 * P, 50), 0x12);
    assert_eq!(b.counters.pages_written_copied_bytes.load(Relaxed), 100, "the gap is skipped");
    assert_eq!(b.counters.pages_written_copied_calls.load(Relaxed), 1);
    assert_eq!(b.counters.pages_written_copy_failed.load(Relaxed), 0);
}

#[test]
fn unshown_pages_and_raw_writes_are_not_copied() {
    let (mut b, f) = shown_section();
    f.world().sections.get_mut(&1).unwrap().fill(0x77);
    // Over the gap only: nothing shows these addresses.
    b.kernel_write(A + 2 * P, P, Some(true));
    // Raw and unspecified writes reach the title address themselves.
    b.kernel_write(A, 10, Some(false));
    b.kernel_write(A, 10, None);
    assert_eq!(f.world().section_maps, 0, "no copy, so no section view");
    assert_eq!(f.title_byte(A, 0), 0x10);
    assert_eq!(b.counters.pages_written_copied_bytes.load(Relaxed), 0);
    // A view that stayed on Wine's own view is skipped as well.
    b.unmapping(A, 2 * P);
    b.placeholder(A, 2 * P);
    b.section(2, P);
    b.views(&[item(A, 2, 2, 0)]); // beyond the section: stays on Wine
    b.kernel_write(A, P, Some(true));
    assert_eq!(b.counters.pages_written_copied_bytes.load(Relaxed), 0);
}

#[test]
fn the_switch_off_copies_nothing_and_keeps_counting() {
    let (mut b, f) = shown_section();
    b.set_repair(false);
    f.world().sections.get_mut(&1).unwrap()[0] = 0xEE;
    b.kernel_write(A, 8, Some(true));
    assert_eq!(f.title_byte(A, 0), 0x10);
    assert_eq!(b.counters.written_pages_on_pool_calls.load(Relaxed), 1);
    assert_eq!(b.counters.pages_written_copied_calls.load(Relaxed), 0);
    assert_eq!(f.world().section_maps, 0);
    assert!(repair_from(None) && repair_from(Some("1")) && !repair_from(Some("0")) && !repair_from(Some(" 0 ")));
}

#[test]
fn a_section_that_cannot_be_viewed_counts_a_failed_copy_and_is_not_tried_again() {
    let (mut b, f) = shown_section();
    f.world().fail_section_map = true;
    b.kernel_write(A, 8, Some(true));
    b.kernel_write(A, 8, Some(true));
    assert_eq!(b.counters.pages_written_copy_failed.load(Relaxed), 2);
    assert_eq!(b.counters.pages_written_copied_calls.load(Relaxed), 0);
    assert_eq!(f.world().section_maps, 1);
    // A failed store counts too.
    let (mut b, f) = shown_section();
    f.world().fail_seed_write = true;
    b.kernel_write(A, 8, Some(true));
    assert_eq!(b.counters.pages_written_copy_failed.load(Relaxed), 1);
}

#[test]
fn the_section_view_is_unmapped_when_the_section_is_gone() {
    let (mut b, f) = shown_section();
    b.kernel_write(A, 8, Some(true));
    assert!(f.world().section_unmaps.is_empty());
    b.section_gone(1);
    assert_eq!(f.world().section_unmaps, vec![1u64 << 40]);
}

#[test]
fn a_section_write_made_while_unshown_is_counted_at_the_next_overlay() {
    let (mut b, f) = shown_section();
    let c = b.counters.clone();
    // Unshow pages 0 and 1 and show them again with the section unchanged: no difference.
    b.unmapping(A, 2 * P);
    b.placeholder(A, 2 * P);
    b.views(&[item(A, 2, 1, 0)]);
    assert_eq!(c.unshown_section_writes.load(Relaxed), 0);
    // Unshow, change one byte of page 1 in the section, show again: one page differs.
    b.unmapping(A, 2 * P);
    b.placeholder(A, 2 * P);
    f.world().sections.get_mut(&1).unwrap()[P as usize + 5000] ^= 1;
    b.views(&[item(A, 2, 1, 0)]);
    assert_eq!(c.unshown_section_writes.load(Relaxed), 1);
    // The sum is used once: another unshow and show without a change adds nothing.
    b.unmapping(A, 2 * P);
    b.placeholder(A, 2 * P);
    b.views(&[item(A, 2, 1, 0)]);
    assert_eq!(c.unshown_section_writes.load(Relaxed), 1);
}

#[test]
fn the_checksum_is_taken_only_when_the_last_view_of_a_page_goes() {
    let (mut b, f) = bridge();
    b.section(1, 2 * P);
    placeholder(&mut b, A, 8);
    f.put_wine(A, 1, 0x30);
    f.put_wine(A + 4 * P, 1, 0x30);
    put_section(&f, 1, 2, 0x30);
    b.views(&[item(A, 1, 1, 0), item(A + 4 * P, 1, 1, 0)]);
    // The first alias goes; the page is still shown at the second address, so a section change does not count.
    b.unmapping(A, P);
    b.placeholder(A, P);
    f.world().sections.get_mut(&1).unwrap()[7] ^= 1;
    b.views(&[item(A, 1, 1, 0)]);
    assert_eq!(b.counters.unshown_section_writes.load(Relaxed), 0);
}
