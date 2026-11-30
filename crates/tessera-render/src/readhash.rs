//! The read-and-hash loop of the copy stage (`World::stage_run`): reading runs of 64 KiB slots of title memory, hashing
//! each and telling which parts could be read.
//!
//! Three things are here that `world.rs` used to do in line: a hash that runs in AVX2 when the CPU has it
//! ([`slot_hash`]), a read that goes on in bulk after a slot that faulted ([`read_slots_resume`]), and the fused loop
//! that reads a few slots, hashes them while they are still in the cache, and can split a run over worker threads
//! ([`read_hash_run`]). The measurements that chose the defaults are in the `bench` test at the end of this file.

use crate::world::{PAGE, Readable, TitleSource};

/// A byte buffer whose address is a multiple of 4096. `process_vm_readv` into a buffer from the global allocator, which sits 16
/// bytes past a page boundary for large blocks, took 16.4 us per 64 KiB slot against 2.8 us for the same read into a
/// page-aligned buffer (measured, `bench_buf`).
pub(crate) struct AlignedBuf {
    ptr: std::ptr::NonNull<u8>,
    cap: usize,
    len: usize,
}

// SAFETY: the buffer is owned memory with no interior sharing.
unsafe impl Send for AlignedBuf {}

impl AlignedBuf {
    const ALIGN: usize = 4096;

    pub(crate) fn new() -> AlignedBuf {
        AlignedBuf { ptr: std::ptr::NonNull::dangling(), cap: 0, len: 0 }
    }

    fn layout(cap: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(cap, Self::ALIGN).expect("buffer size")
    }

    /// Makes the buffer `len` bytes. It never shrinks its allocation. Bytes that were not in the buffer before are zero; the
    /// others keep their value only when the allocation is kept (callers overwrite the whole buffer).
    pub(crate) fn resize(&mut self, len: usize) {
        if len > self.cap {
            if self.cap != 0 {
                // SAFETY: allocated by `alloc_zeroed` with this layout.
                unsafe { std::alloc::dealloc(self.ptr.as_ptr(), Self::layout(self.cap)) };
                self.cap = 0;
                self.len = 0;
            }
            // SAFETY: `len` is non-zero here.
            let p = unsafe { std::alloc::alloc_zeroed(Self::layout(len)) };
            self.ptr = std::ptr::NonNull::new(p).unwrap_or_else(|| std::alloc::handle_alloc_error(Self::layout(len)));
            self.cap = len;
        }
        self.len = len;
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        if self.cap != 0 {
            // SAFETY: allocated by `alloc_zeroed` with this layout.
            unsafe { std::alloc::dealloc(self.ptr.as_ptr(), Self::layout(self.cap)) };
        }
    }
}

impl std::ops::Deref for AlignedBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` points at `cap >= len` initialised bytes (or is dangling with `len` 0).
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl std::ops::DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and we hold `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

/// What the read-and-hash of one slot found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotRead {
    pub how: Readable,
    /// The hash of the bytes in the buffer (0 when `how` is `No`).
    pub hash: u64,
    /// Every byte in the buffer is zero.
    pub zero: bool,
}

/// The reference hash of the copy stage: four 64-bit lanes, a multiply and a rotate per word. Used where the speed does
/// not matter and as the fallback of [`slot_hash`]. `b.len()` must be a multiple of 32.
pub(crate) fn hash_scalar(b: &[u8]) -> (u64, bool) {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut h = [0x243f_6a88_85a3_08d3u64, 0x1319_8a2e_0370_7344, 0xa409_3822_299f_31d0, 0x082e_fa98_ec4e_6c89];
    let mut or = 0u64;
    for c in b.as_chunks::<32>().0 {
        for (i, h) in h.iter_mut().enumerate() {
            let w = u64::from_le_bytes([c[8 * i], c[8 * i + 1], c[8 * i + 2], c[8 * i + 3], c[8 * i + 4], c[8 * i + 5], c[8 * i + 6], c[8 * i + 7]]);
            or |= w;
            *h = (*h ^ w).wrapping_mul(K).rotate_left(31);
        }
    }
    let mut x = 0u64;
    for v in h {
        x = (x ^ v).wrapping_mul(K).rotate_left(27);
    }
    // 0 means "no copy yet" in the table, so a page that hashes to 0 is nudged.
    (x | 1, or == 0)
}

/// Folds the 32-bit lane states into one 64-bit value (every step is a bijection of the running value, so a change in
/// one state always changes the result).
fn fold(lanes: &[u32; 32]) -> u64 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut x = 0u64;
    for v in lanes {
        x = (x ^ u64::from(*v)).wrapping_mul(K).rotate_left(27);
    }
    x | 1
}

/// The change-detection hash of a run of bytes (a multiple of 32) and whether all of it is zero. With AVX2: 32 lanes of
/// 32 bits, each word is xored in, multiplied by an odd constant and xor-shifted (a bijection per step), so any single
/// changed 32-bit word changes the result; a change of several words in one lane cancels with a chance of about 2^-32
/// per lane. Without AVX2 it is [`hash_scalar`]. The two give different values, so one process uses one of them.
pub(crate) fn slot_hash(b: &[u8]) -> (u64, bool) {
    #[cfg(target_arch = "x86_64")]
    if use_avx2() {
        // SAFETY: the CPU has AVX2 (checked by `use_avx2`); `hash_avx2` only reads `b`.
        return unsafe { hash_avx2(b) };
    }
    hash_scalar(b)
}

#[cfg(target_arch = "x86_64")]
fn use_avx2() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_STAGE_HASH").is_none_or(|v| v != "scalar") && is_x86_feature_detected!("avx2"))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn hash_avx2(b: &[u8]) -> (u64, bool) {
    use std::arch::x86_64::*;
    let k = _mm256_set1_epi32(0x9e37_79b1u32 as i32);
    let seed = |i: i32| _mm256_setr_epi32(i, i + 1, i + 2, i + 3, i + 4, i + 5, i + 6, i + 7);
    let mut h = [seed(0x243f_6a88), seed(0x1319_8a2e), seed(0x2409_3822), seed(0x082e_fa98)];
    let mut or = _mm256_setzero_si256();
    let step = |h: __m256i, w: __m256i| {
        let m = _mm256_mullo_epi32(_mm256_xor_si256(h, w), k);
        _mm256_xor_si256(m, _mm256_srli_epi32::<15>(m))
    };
    let (quads, rest) = b.as_chunks::<128>();
    for c in quads {
        let p = c.as_ptr().cast::<__m256i>();
        for (i, h) in h.iter_mut().enumerate() {
            // SAFETY: `c` is 128 bytes, `i < 4`, the load is unaligned.
            let w = unsafe { _mm256_loadu_si256(p.add(i)) };
            or = _mm256_or_si256(or, w);
            *h = step(*h, w);
        }
    }
    // The tail (a multiple of 32 bytes by contract) goes round the same four accumulators.
    for (i, c) in rest.as_chunks::<32>().0.iter().enumerate() {
        // SAFETY: `c` is 32 bytes, the load is unaligned.
        let w = unsafe { _mm256_loadu_si256(c.as_ptr().cast()) };
        or = _mm256_or_si256(or, w);
        h[i & 3] = step(h[i & 3], w);
    }
    let mut lanes = [0u32; 32];
    for (i, h) in h.iter().enumerate() {
        // SAFETY: `lanes[8 * i..]` has 8 u32s, the store is unaligned.
        unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().add(8 * i).cast(), *h) };
    }
    (fold(&lanes), _mm256_testz_si256(or, or) != 0)
}

/// `Readable` of a slot from the number of 4 KiB pieces that could be read.
fn how_of(ok: usize) -> Readable {
    match ok {
        0 => Readable::No,
        16 => Readable::Whole,
        _ => Readable::Partly,
    }
}

/// Like [`crate::world::read_slots`] with the same buffer contents and the same answers, but the bulk read goes on after
/// a slot that faulted: that slot is read in 4 KiB pieces, and the slots after it are read with one call again (the old
/// loop read every slot after the first fault in pieces, 16 calls each).
pub(crate) fn read_slots_resume(src: &dyn TitleSource, base: u64, buf: &mut [u8], how: &mut [Readable]) {
    let page = PAGE as usize;
    let n = buf.len() / page;
    let mut k = 0;
    while k < n {
        let got = src.read(base + k as u64 * PAGE, &mut buf[k * page..]);
        let whole = got / page;
        for h in &mut how[k..k + whole] {
            *h = Readable::Whole;
        }
        k += whole;
        if k >= n {
            break;
        }
        let at = base + k as u64 * PAGE;
        let mut ok = 0;
        for (p, piece) in buf[k * page..(k + 1) * page].chunks_mut(4096).enumerate() {
            if src.read(at + p as u64 * 4096, piece) == piece.len() {
                ok += 1;
            } else {
                piece.fill(0);
            }
        }
        how[k] = how_of(ok);
        k += 1;
    }
}

/// How the read-and-hash loop is run (set from the environment once, see [`Plan::from_env`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Slots read with one call and hashed before the next call (8 slots are 512 KiB; 0 reads the whole run first, as the
    /// old loop did).
    pub chunk: usize,
    /// Threads that share one run (1: the calling thread only).
    pub threads: usize,
    /// Read after a fault with a bulk call again ([`read_slots_resume`]); false is the old loop.
    pub resume: bool,
}

impl Plan {
    /// The old behaviour: one read of the whole run, bulk calls only until the first fault, then the hash.
    #[cfg(test)]
    pub(crate) const OLD: Plan = Plan { chunk: 0, threads: 1, resume: false };

    /// `TESSERA_STAGE_CHUNK` (slots per read, default 0: the whole run), `TESSERA_STAGE_THREADS` (default 1), `TESSERA_STAGE_RESUME`
    /// (default on; `0` for the old loop).
    pub(crate) fn from_env() -> Plan {
        let num = |name: &str, d: usize| std::env::var(name).ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(d);
        Plan { chunk: num("TESSERA_STAGE_CHUNK", 0), threads: num("TESSERA_STAGE_THREADS", 1).clamp(1, 16), resume: num("TESSERA_STAGE_RESUME", 1) != 0 }
    }
}

/// Reads and hashes the slots of `buf` (`buf.len() / 64 KiB` of them, from title address `base`) into `out`.
/// `hasher` is [`slot_hash`] in the stage; the benchmark and the tests pass others.
pub(crate) fn read_hash_run(src: &dyn TitleSource, shared: Option<&(dyn TitleSource + Sync)>, base: u64, buf: &mut [u8], out: &mut [SlotRead], plan: Plan, hasher: fn(&[u8]) -> (u64, bool)) {
    let page = PAGE as usize;
    let n = buf.len() / page;
    debug_assert_eq!(out.len(), n);
    if let Some(src) = shared.filter(|_| plan.threads > 1 && n >= 2 * plan.threads) {
        let per = n.div_ceil(plan.threads);
        std::thread::scope(|s| {
            let mut parts = buf.chunks_mut(per * page).zip(out.chunks_mut(per)).enumerate();
            // The calling thread takes the first part, so `threads - 1` are spawned.
            let first = parts.next();
            for (i, (b, o)) in parts {
                s.spawn(move || read_hash_part(src, base + (i * per) as u64 * PAGE, b, o, plan, hasher));
            }
            if let Some((_, (b, o))) = first {
                read_hash_part(src, base, b, o, plan, hasher);
            }
        });
    } else {
        read_hash_part(src, base, buf, out, plan, hasher);
    }
}

fn read_hash_part(src: &dyn TitleSource, base: u64, buf: &mut [u8], out: &mut [SlotRead], plan: Plan, hasher: fn(&[u8]) -> (u64, bool)) {
    let page = PAGE as usize;
    let n = buf.len() / page;
    let chunk = if plan.chunk == 0 { n.max(1) } else { plan.chunk };
    let mut hows = [Readable::No; 64];
    let mut k = 0;
    while k < n {
        let c = chunk.min(n - k).min(hows.len());
        let b = &mut buf[k * page..(k + c) * page];
        let at = base + k as u64 * PAGE;
        if plan.resume {
            read_slots_resume(src, at, b, &mut hows[..c]);
        } else {
            hows[..c].copy_from_slice(&crate::world::read_slots(src, at, b));
        }
        for j in 0..c {
            out[k + j] = if hows[j] == Readable::No {
                SlotRead { how: Readable::No, hash: 0, zero: true }
            } else {
                let (hash, zero) = hasher(&b[j * page..(j + 1) * page]);
                SlotRead { how: hows[j], hash, zero }
            };
        }
        k += c;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A title memory of 4 KiB pieces; everything else is unreadable.
    struct Fake {
        base: u64,
        pieces: HashMap<u64, Vec<u8>>,
    }

    impl TitleSource for Fake {
        fn read(&self, addr: u64, out: &mut [u8]) -> usize {
            let mut done = 0;
            while done < out.len() {
                let at = addr + done as u64;
                let Some(p) = self.pieces.get(&((at - self.base) / 4096)) else { break };
                let off = ((at - self.base) % 4096) as usize;
                let n = (4096 - off).min(out.len() - done);
                out[done..done + n].copy_from_slice(&p[off..off + n]);
                done += n;
            }
            done
        }
    }

    fn rng(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// `slots` slots at `base`: about a sixth unreadable, a sixth with some pieces missing, a sixth all zero, the rest
    /// random bytes.
    fn random_memory(base: u64, slots: usize, seed: u64) -> Fake {
        let mut s = seed;
        let mut pieces = HashMap::new();
        for slot in 0..slots {
            let kind = rng(&mut s) % 6;
            for p in 0..16u64 {
                let present = match kind {
                    0 => false,
                    1 => !rng(&mut s).is_multiple_of(3),
                    _ => true,
                };
                if !present {
                    continue;
                }
                let bytes: Vec<u8> = if kind == 2 { vec![0; 4096] } else { (0..4096).map(|_| rng(&mut s) as u8).collect() };
                pieces.insert(slot as u64 * 16 + p, bytes);
            }
        }
        Fake { base, pieces }
    }

    fn old_way(src: &Fake, base: u64, slots: usize) -> Vec<SlotRead> {
        let mut buf = vec![0u8; slots * PAGE as usize];
        let hows = crate::world::read_slots(src, base, &mut buf);
        hows.iter()
            .enumerate()
            .map(|(k, &how)| if how == Readable::No { SlotRead { how, hash: 0, zero: true } } else { let (hash, zero) = crate::world::page_hash(&buf[k * PAGE as usize..(k + 1) * PAGE as usize]); SlotRead { how, hash, zero } })
            .collect()
    }

    #[test]
    fn every_plan_gives_the_old_buffer_and_the_same_decisions_on_random_memory_with_holes() {
        let base = 0x40_0000u64;
        for seed in [1u64, 2, 3] {
            let slots = 64;
            let src = random_memory(base, slots, seed * 0x9e37_79b9);
            let mut old_buf = vec![0u8; slots * PAGE as usize];
            crate::world::read_slots(&src, base, &mut old_buf);
            let old = old_way(&src, base, slots);
            assert!(old.iter().any(|r| r.how == Readable::No) && old.iter().any(|r| r.how == Readable::Partly) && old.iter().any(|r| r.zero && r.how == Readable::Whole));
            for plan in [Plan::OLD, Plan { chunk: 0, threads: 1, resume: true }, Plan { chunk: 1, threads: 1, resume: true }, Plan { chunk: 4, threads: 1, resume: true }, Plan { chunk: 4, threads: 1, resume: false }, Plan { chunk: 4, threads: 3, resume: true }, Plan { chunk: 8, threads: 6, resume: true }] {
                let mut buf = vec![0xffu8; slots * PAGE as usize];
                let mut out = vec![SlotRead { how: Readable::No, hash: 7, zero: false }; slots];
                read_hash_run(&src, Some(&src), base, &mut buf, &mut out, plan, hash_scalar);
                assert_eq!(buf, old_buf, "buffer, plan {plan:?}");
                assert_eq!(out, old, "results with the scalar hash, plan {plan:?}");
                // The AVX2 hash gives other values: the decisions (equal to the last copy or not, zero or not) are what must match.
                let mut out2 = out.clone();
                read_hash_run(&src, Some(&src), base, &mut buf, &mut out2, plan, slot_hash);
                for (a, b) in out.iter().zip(&out2) {
                    assert_eq!((a.how, a.zero), (b.how, b.zero));
                }
                // The decisions over all pairs of slots: equal pages hash equal, unequal ones differ.
                for i in 0..slots {
                    for j in i + 1..slots {
                        let same = |o: &[SlotRead]| o[i].how != Readable::No && o[j].how != Readable::No && o[i].hash == o[j].hash;
                        assert_eq!(same(&out), same(&out2), "slots {i} and {j}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_run_after_a_fault_is_read_with_bulk_calls_again() {
        struct Count(Fake, std::cell::Cell<usize>);
        impl TitleSource for Count {
            fn read(&self, addr: u64, out: &mut [u8]) -> usize {
                self.1.set(self.1.get() + 1);
                self.0.read(addr, out)
            }
        }
        let base = 0x40_0000u64;
        let mut src = random_memory(base, 16, 5);
        for p in 0..16 * 16 {
            src.pieces.insert(p, vec![9; 4096]);
        }
        for p in 5 * 16..6 * 16 {
            src.pieces.remove(&p);
        }
        let src = Count(src, std::cell::Cell::new(0));
        let mut buf = vec![0u8; 16 * PAGE as usize];
        let mut how = [Readable::No; 16];
        read_slots_resume(&src, base, &mut buf, &mut how);
        // One bulk call to the hole, 16 piece calls on the hole, one bulk call for the rest.
        assert_eq!(src.1.get(), 1 + 16 + 1);
        assert_eq!(how[4], Readable::Whole);
        assert_eq!(how[5], Readable::No);
        assert_eq!(how[15], Readable::Whole);
    }

    #[test]
    fn the_fast_hash_sees_every_single_word_change_and_every_zero_page() {
        let mut page = vec![0u8; PAGE as usize];
        let (h0, z0) = slot_hash(&page);
        assert!(z0 && h0 != 0);
        let mut seen = std::collections::HashSet::new();
        seen.insert(h0);
        for at in (0..PAGE as usize).step_by(4) {
            page[at] ^= 0x80;
            let (h, z) = slot_hash(&page);
            assert!(!z);
            assert!(seen.insert(h), "a change at {at} gave a hash seen before");
            page[at] ^= 0x80;
        }
        // Lengths that are not a multiple of 128 bytes (the textures' parts) still hash every byte.
        for len in [32usize, 64, 96, 160, 4096 + 32] {
            let mut b = vec![0u8; len];
            let (z, _) = slot_hash(&b);
            for at in [0, len - 1, len / 2] {
                b[at] = 1;
                assert_ne!(slot_hash(&b).0, z, "len {len} at {at}");
                b[at] = 0;
            }
        }
    }

    /// The destination buffer's alignment against `process_vm_readv` (`OFF` = bytes past a page boundary, default 0):
    /// `OFF=16 cargo test -p tessera-render --lib --release --offline -- --ignored --nocapture bench_buf`.
    #[test]
    #[ignore = "a benchmark: run with --release --nocapture"]
    fn bench_buf() {
        use std::time::Instant;
        let slots = 2048usize;
        let page = PAGE as usize;
        let len = slots * page;
        // SAFETY: an anonymous private mapping, filled before it is read.
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
        assert_ne!(p, libc::MAP_FAILED);
        let base = p as u64;
        let mut s = 99u64;
        // SAFETY: inside the mapping.
        for w in unsafe { std::slice::from_raw_parts_mut(p.cast::<u64>(), len / 8) } {
            *w = rng(&mut s);
        }
        let off: usize = std::env::var("OFF").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut raw = vec![0xffu8; 64 * page + 8192];
        let skew = (raw.as_ptr() as usize).wrapping_neg() & 4095;
        let buf = &mut raw[skew + off..skew + off + 64 * page];
        let mut t = Vec::new();
        for _ in 0..4 {
            let st = Instant::now();
            for k in (0..slots).step_by(64) {
                crate::world::SelfMemory.read(base + (k * page) as u64, buf);
            }
            t.push(((st.elapsed().as_secs_f64() / slots as f64 * 1e6) * 100.0).round() / 100.0);
        }
        println!("OFF {off} (buffer address mod 4096 = {}): us per slot {t:?}", buf.as_ptr() as usize & 4095);
        // SAFETY: unmapping our own mapping.
        unsafe { libc::munmap(p, len) };
    }

    /// The numbers of `docs`: `cargo test -p tessera-render --lib --release -- --ignored --nocapture bench`. CPU only: maps
    /// anonymous memory in this process (256 MiB; `TESSERA_BENCH_SLOTS` slots of 64 KiB, `TESSERA_BENCH_RUNS` passes).
    #[test]
    #[ignore = "a benchmark: run with --release --nocapture"]
    #[allow(clippy::type_complexity, clippy::needless_range_loop, clippy::manual_is_multiple_of, clippy::manual_checked_ops)]
    fn bench() {
        use std::time::Instant;
        let slots: usize = std::env::var("TESSERA_BENCH_SLOTS").ok().and_then(|v| v.parse().ok()).unwrap_or(4096);
        let runs: usize = std::env::var("TESSERA_BENCH_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(9);
        let page = PAGE as usize;
        let len = slots * page;
        for shared in [false, true] {
        println!("==== source: {}", if shared { "memfd, every 64 KiB slot its own MAP_SHARED view at a shuffled file offset (like Wine section views)" } else { "one anonymous private mapping" });
        let mut s = 0x1234_5678_9abc_def1u64;
        let p;
        if shared {
            // SAFETY: memfd, sized, then a reserved range with one MAP_FIXED view per slot.
            unsafe {
                let fd = libc::memfd_create(c"bench".as_ptr(), 0);
                assert!(fd >= 0 && libc::ftruncate(fd, len as i64) == 0);
                p = libc::mmap(std::ptr::null_mut(), len, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0);
                assert_ne!(p, libc::MAP_FAILED);
                let mut perm: Vec<usize> = (0..slots).collect();
                for i in (1..slots).rev() {
                    perm.swap(i, (rng(&mut s) % (i as u64 + 1)) as usize);
                }
                let w = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
                assert_ne!(w, libc::MAP_FAILED);
                for (i, &off) in perm.iter().enumerate() {
                    if rng(&mut s) % 5 != 0 {
                        let sl = std::slice::from_raw_parts_mut(w.cast::<u8>().add(off * page), page);
                        for q in sl.chunks_mut(8) {
                            q.copy_from_slice(&rng(&mut s).to_le_bytes()[..q.len()]);
                        }
                    }
                    let v = libc::mmap(p.cast::<u8>().add(i * page).cast(), page, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_FIXED, fd, (off * page) as i64);
                    assert_ne!(v, libc::MAP_FAILED);
                }
                libc::munmap(w, len);
                libc::close(fd);
            }
        } else {
            // SAFETY: an anonymous private mapping of `len` bytes.
            p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
            assert_ne!(p, libc::MAP_FAILED);
            for i in 0..slots {
                if rng(&mut s) % 5 != 0 {
                    // SAFETY: the slot lies inside the mapping.
                    let sl = unsafe { std::slice::from_raw_parts_mut(p.cast::<u8>().add(i * page), page) };
                    for w in sl.chunks_mut(8) {
                        w.copy_from_slice(&rng(&mut s).to_le_bytes()[..w.len()]);
                    }
                }
            }
        }
        let base = p as u64;
        let median = |mut v: Vec<f64>| {
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            v[v.len() / 2]
        };
        let report = |name: &str, per_pass: Vec<f64>, bytes_per_pass: f64, slots_per_pass: usize| {
            let m = median(per_pass.clone());
            let min = per_pass.iter().cloned().fold(f64::MAX, f64::min);
            let max = per_pass.iter().cloned().fold(0.0, f64::max);
            println!("{name:<58} {:7.2} us/slot  {:6.2} GiB/s   (min {:.2}, max {:.2})", m / slots_per_pass as f64 * 1e6, bytes_per_pass / m / (1u64 << 30) as f64, min / slots_per_pass as f64 * 1e6, max / slots_per_pass as f64 * 1e6);
        };
        // Page-aligned buffers: a buffer 16 bytes past a page boundary made every read 6 times slower (see `bench_buf`).
        let mut buf = AlignedBuf::new();
        buf.resize(64 * page);
        buf.fill(0xff);
        let mut out = vec![SlotRead { how: Readable::No, hash: 0, zero: false }; 64];
        let src = crate::world::SelfMemory;
        let avx = is_x86_feature_detected!("avx2");
        println!("avx2 {avx}, {slots} slots ({} MiB), {runs} passes, median", len >> 20);
        for holes in [0usize, 1, 5] {
            // Holes: PROT_NONE slots, `holes` % of them, spread by a fixed pattern (every 100 / holes-th slot).
            let mut hole = vec![false; slots];
            if holes > 0 {
                for (i, h) in hole.iter_mut().enumerate() {
                    *h = i % (100 / holes) == 3;
                    if *h {
                        // SAFETY: protection of a slot of our mapping.
                        unsafe { libc::mprotect((base + (i * page) as u64) as *mut _, page, libc::PROT_NONE) };
                    }
                }
            }
            let readable: usize = hole.iter().filter(|h| !**h).count();
            println!("-- holes {holes} % ({} PROT_NONE slots)", slots - readable);
            let mut pass = |name: &str, f: &mut dyn FnMut(usize, &mut [u8], &mut [SlotRead])| {
                let mut t = Vec::new();
                for _ in 0..runs {
                    let st = Instant::now();
                    let mut k = 0;
                    while k < slots {
                        let c = 64.min(slots - k);
                        f(k, &mut buf[..c * page], &mut out[..c]);
                        k += c;
                    }
                    t.push(st.elapsed().as_secs_f64());
                }
                report(name, t, len as f64, slots);
            };
            let at = |k: usize| base + (k * page) as u64;
            {
                // Today's buffer: from the global allocator, 16 bytes past a page boundary (the address the allocator gives a Vec of this size).
                let mut raw = vec![0xffu8; 64 * page + 8192];
                let skew = (raw.as_ptr() as usize).wrapping_neg() & 4095;
                let mis = &mut raw[skew + 16..skew + 16 + 64 * page];
                let mut t = Vec::new();
                let mut out2 = vec![SlotRead { how: Readable::No, hash: 0, zero: false }; 64];
                for _ in 0..runs {
                    let st = Instant::now();
                    for k in (0..slots).step_by(64) {
                        let c = 64.min(slots - k);
                        read_hash_run(&src, Some(&src), base + (k * page) as u64, &mut mis[..c * page], &mut out2[..c], Plan::OLD, hash_scalar);
                    }
                    t.push(st.elapsed().as_secs_f64());
                }
                report("A' today, buffer 16 bytes past a page (as the Vec scratch)", t, len as f64, slots);
            }
            pass("A  today: readv 64 slots + scalar hash (old loop)", &mut |k, b, o| read_hash_run(&src, Some(&src), at(k), b, o, Plan::OLD, hash_scalar));
            pass("A0 readv 64 slots only (old loop, no hash)", &mut |k, b, _| {
                crate::world::read_slots(&src, at(k), b);
            });
            pass("A1 readv 64 slots only, resume after fault", &mut |k, b, _| {
                let mut h = [Readable::No; 64];
                let n = b.len() / page;
                read_slots_resume(&src, at(k), b, &mut h[..n]);
            });
            pass("C1 resume + scalar hash, whole run first", &mut |k, b, o| read_hash_run(&src, Some(&src), at(k), b, o, Plan { chunk: 0, threads: 1, resume: true }, hash_scalar));
            pass("C2 resume + avx2 hash, whole run first", &mut |k, b, o| read_hash_run(&src, Some(&src), at(k), b, o, Plan { chunk: 0, threads: 1, resume: true }, slot_hash));
            for chunk in [1usize, 2, 4, 8, 16] {
                pass(&format!("C3 resume + avx2 hash, fused chunk {chunk} slots"), &mut |k, b, o| read_hash_run(&src, Some(&src), at(k), b, o, Plan { chunk, threads: 1, resume: true }, slot_hash));
            }
            pass("C3s resume + scalar hash, fused chunk 4 slots", &mut |k, b, o| read_hash_run(&src, Some(&src), at(k), b, o, Plan { chunk: 4, threads: 1, resume: true }, hash_scalar));
            let mem = std::fs::File::open("/proc/self/mem").unwrap();
            pass("C4 pread /proc/self/mem 64 slots + avx2 hash", &mut |k, b, o| {
                let mut h = [Readable::No; 64];
                let n = b.len() / page;
                struct Mem<'a>(&'a std::fs::File);
                impl TitleSource for Mem<'_> {
                    fn read(&self, addr: u64, out: &mut [u8]) -> usize {
                        use std::os::unix::fs::FileExt;
                        self.0.read_at(out, addr).unwrap_or(0)
                    }
                }
                read_slots_resume(&Mem(&mem), at(k), b, &mut h[..n]);
                for j in 0..n {
                    o[j] = if h[j] == Readable::No { SlotRead { how: Readable::No, hash: 0, zero: true } } else { let (hash, zero) = slot_hash(&b[j * page..(j + 1) * page]); SlotRead { how: h[j], hash, zero } };
                }
            });
            if holes == 0 {
                // In place: no copy, no fault handling (the memory is known to be readable here). Ceiling for a guarded read.
                pass("D  direct in-place avx2 hash (no copy, cold)", &mut |k, b, o| {
                    for j in 0..b.len() / page {
                        // SAFETY: slots of our own mapping, all readable in this scenario.
                        let sl = unsafe { std::slice::from_raw_parts(at(k + j) as *const u8, page) };
                        let (hash, zero) = slot_hash(sl);
                        o[j] = SlotRead { how: Readable::Whole, hash, zero };
                    }
                });
                pass("D' direct in-place scalar hash (no copy, cold)", &mut |k, b, o| {
                    for j in 0..b.len() / page {
                        // SAFETY: as above.
                        let sl = unsafe { std::slice::from_raw_parts(at(k + j) as *const u8, page) };
                        let (hash, zero) = hash_scalar(sl);
                        o[j] = SlotRead { how: Readable::Whole, hash, zero };
                    }
                });
                // The hash alone on one buffer that stays in L2.
                let sl: Vec<u8> = (0..page).map(|i| (i * 31) as u8).collect();
                for (name, f) in [("B1 scalar hash, one slot in L2", hash_scalar as fn(&[u8]) -> (u64, bool)), ("B2 avx2 hash, one slot in L2", slot_hash)] {
                    let mut t = Vec::new();
                    for _ in 0..runs {
                        let st = Instant::now();
                        let mut x = 0u64;
                        for _ in 0..slots {
                            x ^= f(std::hint::black_box(&sl)).0;
                        }
                        std::hint::black_box(x);
                        t.push(st.elapsed().as_secs_f64());
                    }
                    report(name, t, len as f64, slots);
                }
                // Copy alone (memcpy of the touched slots), for the floor of any copy-out design.
                pass("E  memcpy 64 KiB slots out of the mapping (cold)", &mut |k, b, _| {
                    for j in 0..b.len() / page {
                        // SAFETY: as above; `b` is a separate buffer.
                        let sl = unsafe { std::slice::from_raw_parts(at(k + j) as *const u8, page) };
                        b[j * page..(j + 1) * page].copy_from_slice(sl);
                    }
                });
            }
            // Compare the live 64-slot run with a scope that spans the entire pass. Both use the default read and hash.
            for t in [1usize, 2, 4, 6] {
                pass(&format!("P1 default read+hash, {t} threads per 64-slot run"), &mut |k, b, o| read_hash_run(&src, Some(&src), at(k), b, o, Plan { chunk: 0, threads: t, resume: true }, slot_hash));
            }
            for t in [1usize, 2, 4, 6] {
                // Reuse warmed scratch so the timing covers the reads, hashes and thread dispatch.
                let mut scratch: Vec<_> = (0..t).map(|_| {
                    let mut buf = AlignedBuf::new();
                    buf.resize(64 * page);
                    buf.fill(0xff);
                    (buf, [SlotRead { how: Readable::No, hash: 0, zero: false }; 64])
                }).collect();
                let plan = Plan { chunk: 0, threads: 1, resume: true };
                let work = |w: usize, buf: &mut AlignedBuf, out: &mut [SlotRead; 64]| {
                    for k in (0..slots).step_by(64).skip(w).step_by(t) {
                        let c = 64.min(slots - k);
                        read_hash_run(&src, None, at(k), &mut buf[..c * page], &mut out[..c], plan, slot_hash);
                        std::hint::black_box(&out[..c]);
                    }
                };
                let mut times = Vec::new();
                for _ in 0..runs {
                    let st = Instant::now();
                    let (first, rest) = scratch.split_first_mut().unwrap();
                    if rest.is_empty() {
                        work(0, &mut first.0, &mut first.1);
                    } else {
                        std::thread::scope(|scope| {
                            for (w, (buf, out)) in rest.iter_mut().enumerate() {
                                scope.spawn(move || work(w + 1, buf, out));
                            }
                            work(0, &mut first.0, &mut first.1);
                        });
                    }
                    times.push(st.elapsed().as_secs_f64());
                }
                report(&format!("P2 default read+hash, {t} threads per pass"), times, len as f64, slots);
            }
            for t in [1usize, 2, 4, 6] {
                // Match the renderer's batching: up to 64 contiguous slots per worker.
                let batch_slots = 64 * t;
                let mut batch = AlignedBuf::new();
                batch.resize(batch_slots * page);
                batch.fill(0xff);
                let mut reads = vec![SlotRead { how: Readable::No, hash: 0, zero: true }; batch_slots];
                let plan = Plan { chunk: 0, threads: t, resume: true };
                let times = (0..runs).map(|_| {
                    let st = Instant::now();
                    for k in (0..slots).step_by(batch_slots) {
                        let count = batch_slots.min(slots - k);
                        read_hash_run(&src, Some(&src), at(k), &mut batch[..count * page], &mut reads[..count], plan, slot_hash);
                        std::hint::black_box(&reads[..count]);
                    }
                    st.elapsed().as_secs_f64()
                }).collect();
                report(&format!("P3 default read+hash, {t} threads per stage batch"), times, len as f64, slots);
            }
            if holes > 0 {
                for (i, h) in hole.iter().enumerate() {
                    if *h {
                        // SAFETY: restoring the protection.
                        unsafe { libc::mprotect((base + (i * page) as u64) as *mut _, page, libc::PROT_READ | libc::PROT_WRITE) };
                    }
                }
            }
        }
        // SAFETY: unmapping our own mapping.
        unsafe { libc::munmap(p, len) };
        }
    }
}
