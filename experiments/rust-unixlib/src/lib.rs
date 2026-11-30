//! Minimal Rust Wine unix library. Entries are called from the PE side through
//! __wine_unix_call_dispatcher(handle, code, args). No dependencies: only std and libc's syscall().
use std::ffi::c_void;
use std::sync::atomic::{fence, AtomicI32, AtomicU32, AtomicU64, Ordering::*};
use std::sync::Mutex;
use std::thread::JoinHandle;

extern "C" {
    fn syscall(n: i64, ...) -> i64;
}
const SYS_GETPID: i64 = 39;
const SYS_GETTID: i64 = 186;
const SYS_FUTEX: i64 = 202;
const FUTEX_WAIT_PRIVATE: i64 = 128;
const FUTEX_WAKE_PRIVATE: i64 = 1 | 128;

fn gettid() -> i32 {
    unsafe { syscall(SYS_GETTID) as i32 }
}

// ---- entry 0: add two numbers ----
#[repr(C)]
struct AddArgs {
    a: i64,
    b: i64,
    out: i64,
}
extern "C" fn add(p: *mut c_void) -> u32 {
    let a = unsafe { &mut *(p as *mut AddArgs) };
    a.out = a.a + a.b;
    0
}

// ---- entry 1: the calling thread's Linux tid (and pid) ----
#[repr(C)]
struct TidArgs {
    tid: i32,
    pid: i32,
}
extern "C" fn tid(p: *mut c_void) -> u32 {
    let a = unsafe { &mut *(p as *mut TidArgs) };
    a.tid = gettid();
    a.pid = unsafe { syscall(SYS_GETPID) as i32 };
    0
}

// ---- entry 2: nothing (round-trip cost) ----
extern "C" fn noop(_p: *mut c_void) -> u32 {
    0
}

// ---- entries 3, 4: a plain std::thread that does pure Linux work and reports through shared memory ----
#[repr(C)]
struct Worker {
    counter: AtomicU64, // bumped by the worker
    stop: AtomicU32,    // set by the PE side
    tid: AtomicI32,     // worker's Linux tid
    pid: AtomicI32,
    started: AtomicU32,
    result: AtomicU64,
}
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

#[repr(C)]
struct WorkerArgs {
    shm: *mut Worker,
}
struct SendPtr<T>(*mut T);
unsafe impl<T> Send for SendPtr<T> {}

extern "C" fn worker_start(p: *mut c_void) -> u32 {
    let a = unsafe { &*(p as *const WorkerArgs) };
    let shm = SendPtr(a.shm);
    let h = std::thread::Builder::new().name("tessera-worker".into()).spawn(move || {
        let shm = shm; let shm = unsafe { &*shm.0 };
        shm.tid.store(gettid(), Release);
        shm.pid.store(unsafe { syscall(SYS_GETPID) as i32 }, Release);
        shm.started.store(1, Release);
        let mut x: u64 = 0x9e3779b97f4a7c15;
        let mut sum: u64 = 0;
        let mut n: u64 = 0;
        while shm.stop.load(Acquire) == 0 {
            for _ in 0..(1 << 16) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                sum = sum.wrapping_add(x);
            }
            n += 1;
            shm.counter.store(n, Release);
        }
        shm.result.store(sum, Release);
    });
    match h {
        Ok(h) => {
            *WORKER.lock().unwrap() = Some(h);
            0
        }
        Err(_) => 1,
    }
}
extern "C" fn worker_join(_p: *mut c_void) -> u32 {
    if let Some(h) = WORKER.lock().unwrap().take() {
        let _ = h.join();
    }
    0
}

// ---- entries 5..8: SPSC ring consumer on a native thread; PE side is the producer ----
const RING_N: usize = 4096;
#[repr(C)]
struct Rec {
    w: [u64; 8],
}
#[repr(C)]
struct Ring {
    head: AtomicU64,
    _p0: [u8; 56],
    tail: AtomicU64,
    _p1: [u8; 56],
    sleeping: AtomicU32,
    stop: AtomicU32,
    ack: AtomicU64,
    checksum: AtomicU64,
    consumed: AtomicU64,
    spin_limit: AtomicU32,
    tid: AtomicI32,
    sleeps: AtomicU64,
    _p2: [u8; 64],
    recs: [Rec; RING_N],
}
static RING: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

extern "C" fn ring_start(p: *mut c_void) -> u32 {
    let a = unsafe { &*(p as *const WorkerArgs) };
    let r = SendPtr(a.shm as *mut Ring);
    let h = std::thread::spawn(move || {
        let r = r; let r = unsafe { &*r.0 };
        r.tid.store(gettid(), Release);
        let mut spins = 0u32;
        loop {
            let tail = r.tail.load(Relaxed);
            let head = r.head.load(Acquire);
            if tail != head {
                let rec = &r.recs[(tail as usize) % RING_N];
                let seq = rec.w[0];
                r.checksum.fetch_add(seq ^ rec.w[7], Relaxed);
                r.consumed.fetch_add(1, Relaxed);
                r.tail.store(tail + 1, Release);
                r.ack.store(seq, Release);
                spins = 0;
                continue;
            }
            if r.stop.load(Acquire) != 0 {
                break;
            }
            spins += 1;
            if spins < r.spin_limit.load(Relaxed) {
                std::hint::spin_loop();
                continue;
            }
            // Go to sleep: announce, re-check, futex-wait on the flag.
            r.sleeping.store(1, SeqCst);
            fence(SeqCst);
            if r.head.load(SeqCst) != tail || r.stop.load(SeqCst) != 0 {
                r.sleeping.store(0, SeqCst);
                spins = 0;
                continue;
            }
            r.sleeps.fetch_add(1, Relaxed);
            unsafe {
                syscall(SYS_FUTEX, &r.sleeping as *const AtomicU32, FUTEX_WAIT_PRIVATE, 1i64, 0i64, 0i64, 0i64);
            }
            spins = 0;
        }
    });
    *RING.lock().unwrap() = Some(h);
    0
}
// The PE side saw `sleeping == 1`, cleared it, and asks for the wake-up.
extern "C" fn ring_wake(p: *mut c_void) -> u32 {
    let r = unsafe { &*(*(p as *const WorkerArgs)).shm.cast::<Ring>() };
    unsafe {
        syscall(SYS_FUTEX, &r.sleeping as *const AtomicU32, FUTEX_WAKE_PRIVATE, 1i64, 0i64, 0i64, 0i64);
    }
    0
}
extern "C" fn ring_join(p: *mut c_void) -> u32 {
    let r = unsafe { &*(*(p as *const WorkerArgs)).shm.cast::<Ring>() };
    r.stop.store(1, SeqCst);
    r.sleeping.store(0, SeqCst);
    unsafe {
        syscall(SYS_FUTEX, &r.sleeping as *const AtomicU32, FUTEX_WAKE_PRIVATE, 1i64, 0i64, 0i64, 0i64);
    }
    if let Some(h) = RING.lock().unwrap().take() {
        let _ = h.join();
    }
    0
}

#[no_mangle]
#[used]
pub static __wine_unix_call_funcs: [extern "C" fn(*mut c_void) -> u32; 9] =
    [add, tid, noop, worker_start, worker_join, ring_start, ring_wake, ring_join, noop];
