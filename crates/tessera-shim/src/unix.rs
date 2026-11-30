//! The link to the native renderer: the Wine unix library `tessera_native.so` (`docs/research/21-live-link.md`, "For the
//! shim"; `docs/research/25-first-live-picture.md`).
//!
//! `UnixLibrary::connect` loads the library with `NtQueryVirtualMemory(MemoryWineLoadUnixLibByName)` and calls its entries
//! through `__wine_unix_call_dispatcher`, as `crates/tessera-native/tests/wine/pool_test.c` does. Then `INIT` (ABI 3) and
//! `LIVE_INIT`. A batch goes through `LIVE_SUBMIT`; a pump thread (`Context::start_pump`) calls [`Backend::wait_completed`], which
//! is `LIVE_WAIT`, and completes the fences and bottom-of-pipe writes of the batches the renderer has finished.
//!
//! The call itself is a boxed closure, so the whole thing is tested on Linux with a fake library.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tessera_proto::native::{self, LiveInitArgs, LiveRecording, LiveSubmitArgs, LiveTargetArgs, LiveWaitArgs, WindowMode, entry, live_state, status};

use crate::backend::{Backend, BackendError, Batch, Completion};
use crate::log::shim_log;
use crate::window::{TargetCmd, TargetReply, Timing, Tracker, WindowHost};

/// One call of an entry: `(entry number, block)` to the status.
pub type UnixCall = Box<dyn Fn(u32, *mut c_void) -> u32 + Send + Sync>;

/// The Wine unix library as a batch backend.
pub struct UnixLibrary {
    call: Option<UnixCall>,
    lost: AtomicBool,
    device: String,
    last: Mutex<LiveWaitArgs>,
    submitted: AtomicU64,
    /// The title's window as the place for the pictures (`WINDOW=title`); `None` for the other modes.
    window: Mutex<Option<Tracker>>,
}

/// The unix library is being shut down (`shutdown_native`): no entry is called any more.
static CLOSING: AtomicBool = AtomicBool::new(false);
/// Threads that are inside an entry of the library now.
static IN_CALLS: AtomicU32 = AtomicU32::new(0);
/// The call that runs the `SHUTDOWN` entry; set when the library was loaded.
static SHUTDOWN_CALL: Mutex<Option<SharedCall>> = Mutex::new(None);

/// A call of an entry that several owners share.
pub type SharedCall = Arc<dyn Fn(u32, *mut c_void) -> u32 + Send + Sync>;

/// Ends the native renderer in an orderly way, before the process ends: no new entry call is started, `SHUTDOWN` stops the
/// renderer (its thread and the window thread are joined inside the library), and the calls that were in progress are waited
/// for (at most five seconds). Wine ends a process by killing its other threads first (`RtlExitUserProcess` calls
/// `NtTerminateProcess(0)` before the DLLs' detach), and a thread killed inside a call of the library is unwound through
/// Rust frames, which prints `FATAL: exception not rethrown`; with no thread inside a call nothing is. Safe to call twice and
/// from any thread; without a library it does nothing.
pub fn shutdown_native() {
    let Some(call) = SHUTDOWN_CALL.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    shutdown_with(&*call, &CLOSING, &IN_CALLS);
}

/// The body of [`shutdown_native`] over the flag and the counter it uses (the tests use their own).
fn shutdown_with(call: &(dyn Fn(u32, *mut c_void) -> u32 + Send + Sync), closing: &AtomicBool, in_calls: &AtomicU32) -> u32 {
    closing.store(true, Ordering::SeqCst);
    let t = Instant::now();
    let mut args = native::ShutdownArgs::default();
    let st = call(entry::SHUTDOWN, (&raw mut args).cast());
    while in_calls.load(Ordering::SeqCst) != 0 && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(2));
    }
    shim_log!("tessera-shim: the native renderer was shut down (status {st}, {:?}; {} calls still inside)", t.elapsed(), in_calls.load(Ordering::SeqCst));
    st
}

/// Remembers how to call `SHUTDOWN` for [`shutdown_native`].
pub fn register_shutdown(call: SharedCall) {
    *SHUTDOWN_CALL.lock().unwrap_or_else(|e| e.into_inner()) = Some(call);
}

/// Bytes below which the range is never made smaller: 128 GiB, a little under twice the recorded span (67.5 GiB).
const MIN_END: u64 = 128 << 30;
/// Bytes above which the range is never made larger: 1 TiB (the largest address the HLE's default XMem range gives).
const MAX_END: u64 = 1 << 40;
const TITLE_BASE: u64 = 0x1_0000;
const GIB: u64 = 1 << 30;

/// The default live address range a shared mirror must cover before the title reserves memory.
pub const LIVE_MIRROR_RANGE: (u64, u64) = (TITLE_BASE, MAX_END - TITLE_BASE);

/// The title range for the renderer from what the run has shown: `high_water` is the highest end of any range of title memory
/// the HLE has reserved so far (its notices to the facade), `0` if none. The range is `[0x10000, end)` where `end` is
/// 1.5 times the high-water mark rounded up to a GiB, at least 128 GiB, at most 1 TiB.
///
/// `TESSERA_TITLE_RANGE=<base>:<span>` (decimal or `0x` hex) overrides it; the second element of the result says where the
/// range came from.
pub fn title_range(high_water: u64, override_text: Option<&str>) -> ((u64, u64), &'static str) {
    if let Some(text) = override_text {
        let num = |s: &str| {
            let s = s.trim();
            match s.strip_prefix("0x") {
                Some(h) => u64::from_str_radix(h, 16).ok(),
                None => s.parse::<u64>().ok(),
            }
        };
        if let Some((b, s)) = text.split_once(':')
            && let (Some(base), Some(span)) = (num(b), num(s))
            && base != 0
            && base % 65536 == 0
            && span != 0
        {
            return ((base, span), "TESSERA_TITLE_RANGE");
        }
        shim_log!("tessera-shim: TESSERA_TITLE_RANGE={text:?} is not <base>:<span> with a non-zero 64 KiB aligned base; ignored");
    }
    let wanted = high_water.saturating_add(high_water / 2).div_ceil(GIB) * GIB;
    let end = wanted.clamp(MIN_END, MAX_END);
    ((TITLE_BASE, end - TITLE_BASE), if high_water == 0 { "default (nothing reserved yet)" } else { "1.5 x the highest title memory reserved so far" })
}

fn c_string(bytes: &[u8]) -> String {
    let n = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..n]).into_owned()
}

/// The dispatcher of `tessera_native.so`, loaded into this Wine process (no `INIT` is made); for [`crate::pool_link`].
#[cfg(windows)]
pub(crate) fn load_dispatch(path: Option<&str>) -> Result<SharedCall, String> {
    windows::load(path)
}

pub(crate) fn initialize(call: &(dyn Fn(u32, *mut c_void) -> u32 + Send + Sync)) -> Result<u32, String> {
    let mut init = native::InitArgs { abi_version: native::ABI_VERSION, ..Default::default() };
    let st = call(entry::INIT, (&raw mut init).cast());
    if st != status::OK {
        return Err(format!("INIT answered status {st} (library ABI {}, ours {})", init.library_abi_version, native::ABI_VERSION));
    }
    Ok(init.pid)
}

impl UnixLibrary {
    /// A backend that is not connected: every submit answers `NotConnected`.
    pub fn disconnected() -> UnixLibrary {
        UnixLibrary { call: None, lost: AtomicBool::new(false), device: String::new(), last: Mutex::new(LiveWaitArgs::default()), submitted: AtomicU64::new(0), window: Mutex::new(None) }
    }

    /// Runs `INIT` and `LIVE_INIT` through `call`. `flags` are the `LIVE_*` flags.
    pub fn connect_with(call: UnixCall, title_base: u64, title_span: u64, flags: u32) -> Result<UnixLibrary, String> {
        let pid = initialize(&*call)?;
        Self::connect_initialized(call, pid, title_base, title_span, flags)
    }

    pub(crate) fn connect_initialized(call: UnixCall, pid: u32, title_base: u64, title_span: u64, flags: u32) -> Result<UnixLibrary, String> {
        let mut live = LiveInitArgs { title_base, title_span, flags, ..Default::default() };
        let st = call(entry::LIVE_INIT, (&raw mut live).cast());
        if st != status::OK {
            let why = match st {
                status::BAD_ARGUMENT => "BAD_ARGUMENT (the title range was refused: see the library's lines above)",
                status::NO_VULKAN => "NO_VULKAN (no usable Vulkan device or an extension is missing)",
                status::POOL_STATE if flags & native::LIVE_USE_POOL != 0 => "POOL_STATE (no shared pool is available, or LIVE_INIT ran before)",
                status::POOL_STATE => "POOL_STATE (LIVE_INIT ran before)",
                _ => "an unexpected status",
            };
            return Err(format!("LIVE_INIT answered status {st}: {why}"));
        }
        let device = c_string(&live.device_name);
        shim_log!("tessera-shim: native renderer up: pid {pid} device {device}; title range {title_base:#x}..{:#x}", title_base + title_span);
        Ok(UnixLibrary { call: Some(call), lost: AtomicBool::new(false), device, last: Mutex::new(LiveWaitArgs::default()), submitted: AtomicU64::new(0), window: Mutex::new(None) })
    }

    /// Loads `tessera_native.so` into this Wine process and connects. `path` is a Windows path (`Z:\path\to\tessera_native.so`);
    /// `None` takes `tessera_native.so` beside the executable.
    #[cfg(windows)]
    pub fn connect(path: Option<&str>, title_base: u64, title_span: u64, flags: u32) -> Result<UnixLibrary, String> {
        let dispatch = windows::load(path)?;
        let shared = dispatch.clone();
        let lib = Self::connect_with(Box::new(move |code, args| shared(code, args)), title_base, title_span, flags)?;
        register_shutdown(dispatch);
        Ok(lib)
    }

    /// With `mode` [`WindowMode::Title`], finds the title's window at its presents and tells the renderer to show there
    /// (`window::Tracker`). The `LIVE_INIT` flags of the mode are [`WindowMode::live_flags`].
    pub fn with_window(self, mode: WindowMode, host: Box<dyn WindowHost>, timing: Timing) -> UnixLibrary {
        if mode == WindowMode::Title {
            *self.window.lock().unwrap_or_else(|e| e.into_inner()) = Some(Tracker::new(mode, host, timing));
        }
        self
    }

    /// The device the renderer uses.
    pub fn device_name(&self) -> &str {
        &self.device
    }

    fn call<A>(&self, entry: u32, args: &mut A) -> Option<u32> {
        let c = self.call.as_ref()?;
        // Counted before the closing flag is read, so that `shutdown_native` either sees this call or this call sees the flag.
        IN_CALLS.fetch_add(1, Ordering::SeqCst);
        let st = if CLOSING.load(Ordering::SeqCst) { status::DEVICE_LOST } else { c(entry, (args as *mut A).cast()) };
        IN_CALLS.fetch_sub(1, Ordering::SeqCst);
        Some(st)
    }

    /// `LIVE_TARGET`.
    fn send_target(&self, cmd: TargetCmd) -> TargetReply {
        let mut a = LiveTargetArgs { mode: cmd.mode, drawable: cmd.drawable, ..Default::default() };
        let st = self.call(entry::LIVE_TARGET, &mut a).unwrap_or(status::NOT_LIVE);
        TargetReply { status: st, size: (a.width, a.height), message: c_string(&a.message) }
    }

    fn mark_lost(&self, why: &str) {
        if !self.lost.swap(true, Ordering::Relaxed) {
            shim_log!("tessera-shim: the native renderer is lost ({why}); no more batches go to it and fences complete at once");
        }
    }

    /// `LIVE_SUBMIT` for one batch; the serial it got.
    fn submit_batch(&self, b: &Batch<'_>) -> Result<u64, BackendError> {
        if self.call.is_none() {
            return Err(BackendError::NotConnected);
        }
        if self.lost.load(Ordering::Relaxed) || CLOSING.load(Ordering::SeqCst) {
            return Err(BackendError::DeviceLost);
        }
        let recordings: Vec<LiveRecording> = b.recordings.iter().map(|r| LiveRecording { tag: r.tag, reserved: 0, words: r.words.as_ptr() as u64, count: r.words.len() as u64 }).collect();
        let mut args = LiveSubmitArgs {
            definitions: b.definitions.as_ptr() as u64,
            definitions_words: b.definitions.len() as u64,
            recordings: recordings.as_ptr() as u64,
            recording_count: recordings.len() as u32,
            queue: b.queue.as_ptr() as u64,
            queue_words: b.queue.len() as u64,
            ..Default::default()
        };
        let st = self.call(entry::LIVE_SUBMIT, &mut args).unwrap_or(status::NOT_LIVE);
        match st {
            status::OK => {
                self.submitted.store(args.serial, Ordering::Relaxed);
                Ok(args.serial)
            }
            status::BAD_RECORDS => Err(BackendError::InvalidRecords),
            status::DEVICE_LOST | status::NOT_LIVE => {
                if !CLOSING.load(Ordering::SeqCst) {
                    self.mark_lost(&format!("LIVE_SUBMIT status {st}, state {}", args.state));
                }
                Err(BackendError::DeviceLost)
            }
            other => {
                shim_log!("tessera-shim: LIVE_SUBMIT answered status {other}");
                Err(BackendError::NotConnected)
            }
        }
    }
}

impl Backend for UnixLibrary {
    fn name(&self) -> &'static str {
        "unix-library"
    }

    fn submit(&self, batch: Batch<'_>) -> Result<(), BackendError> {
        self.submit_batch(&batch).map(|_| ())
    }

    fn submit_serial(&self, batch: Batch<'_>) -> Result<Option<u64>, BackendError> {
        self.submit_batch(&batch).map(Some)
    }

    fn wait_completed(&self, after: u64, timeout_ms: u32) -> Completion {
        let mut a = LiveWaitArgs { after, timeout_ms, ..Default::default() };
        let Some(st) = self.call(entry::LIVE_WAIT, &mut a) else { return Completion::Unsupported };
        if CLOSING.load(Ordering::SeqCst) {
            return Completion::Lost;
        }
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = a;
        match st {
            status::OK => Completion::Done(a.completed),
            status::DEVICE_LOST => {
                self.mark_lost(&format!("LIVE_WAIT state {}", a.state));
                Completion::Lost
            }
            other => {
                self.mark_lost(&format!("LIVE_WAIT status {other}"));
                Completion::Lost
            }
        }
    }

    fn dedupe_shaders(&self) -> bool {
        true
    }

    fn present_tick(&self) {
        // The title's present thread must not wait for another thread's look at the window.
        let Ok(mut guard) = self.window.try_lock() else { return };
        let Some(tracker) = guard.as_mut() else { return };
        if tracker.finished() {
            return;
        }
        tracker.on_present(Instant::now(), &mut |cmd| self.send_target(cmd));
    }

    fn status_line(&self) -> String {
        let a = *self.last.lock().unwrap_or_else(|e| e.into_inner());
        let state = match a.state {
            live_state::RUNNING => "running",
            live_state::LOST => "LOST",
            live_state::FAILED => "FAILED",
            _ => "stopped",
        };
        format!(
            "native={state} submitted={} completed={} executes={} presents={} issued={} dropped={} unready={} refused={} pages_copied={}",
            self.submitted.load(Ordering::Relaxed),
            a.completed,
            a.executes,
            a.presents,
            a.issued,
            a.dropped,
            a.unready,
            a.refused,
            a.pages_copied
        )
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "GetModuleHandleA"]
        fn module_handle(name: *const u8) -> *mut c_void;
        #[link_name = "GetProcAddress"]
        fn proc_address(module: *mut c_void, name: *const i8) -> Option<unsafe extern "system" fn()>;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetModuleFileNameW(module: *mut c_void, buffer: *mut u16, size: u32) -> u32;
    }

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum: u16,
        buffer: *mut u16,
    }

    type Query = unsafe extern "system" fn(*mut c_void, *mut UnicodeString, i32, *mut c_void, usize, *mut usize) -> i32;
    type Dispatcher = unsafe extern "system" fn(u64, u32, *mut c_void) -> i32;
    /// `MemoryWineLoadUnixLibByName`.
    const LOAD_UNIX_LIB_BY_NAME: i32 = 1002;

    fn nt_path(path: Option<&str>) -> Result<Vec<u16>, String> {
        let mut wide: Vec<u16> = match path {
            Some(p) => p.encode_utf16().collect(),
            None => {
                let mut buf = vec![0u16; 1024];
                // SAFETY: a plain call with a buffer of the stated size.
                let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
                if n == 0 || n >= buf.len() {
                    return Err("GetModuleFileNameW failed".into());
                }
                buf.truncate(n);
                let slash = buf.iter().rposition(|&c| c == u16::from(b'\\')).ok_or("the executable's path has no directory")?;
                buf.truncate(slash + 1);
                buf.extend("tessera_native.so".encode_utf16());
                buf
            }
        };
        let mut nt: Vec<u16> = "\\??\\".encode_utf16().collect();
        nt.append(&mut wide);
        Ok(nt)
    }

    pub(super) fn load(path: Option<&str>) -> Result<SharedCall, String> {
        // SAFETY: lookups in ntdll, which every process has; the function and the variable are Wine's.
        let (query, dispatcher): (Query, Dispatcher) = unsafe {
            let ntdll = module_handle(c"ntdll.dll".as_ptr().cast());
            if ntdll.is_null() {
                return Err("no ntdll".into());
            }
            let q = proc_address(ntdll, c"NtQueryVirtualMemory".as_ptr());
            // The export is a variable that holds the dispatcher's address, not the function.
            let d = proc_address(ntdll, c"__wine_unix_call_dispatcher".as_ptr());
            let (Some(q), Some(d)) = (q, d) else {
                return Err("this is not Wine (ntdll has no __wine_unix_call_dispatcher)".into());
            };
            (std::mem::transmute::<unsafe extern "system" fn(), Query>(q), *(d as usize as *const Dispatcher))
        };
        let mut nt = nt_path(path)?;
        let shown = String::from_utf16_lossy(&nt);
        let chars = nt.len();
        nt.push(0);
        let mut name = UnicodeString { length: (chars * 2) as u16, maximum: (chars * 2 + 2) as u16, buffer: nt.as_mut_ptr() };
        let mut result = [0u64; 2];
        // SAFETY: `name` and `result` live through the call; the query is Wine's.
        let st = unsafe { query(GetCurrentProcess(), &mut name, LOAD_UNIX_LIB_BY_NAME, result.as_mut_ptr().cast(), size_of_val(&result), std::ptr::null_mut()) };
        if st != 0 {
            return Err(format!("loading the unix library {shown}: NTSTATUS {st:#x} (is the file there, and is it a Wine unix library?)"));
        }
        let handle = result[1];
        Ok(Arc::new(move |code, args| {
            // SAFETY: Wine's dispatcher with the handle it gave and a block of the entry's type.
            unsafe { dispatcher(handle, code, args) as u32 }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;

    use crate::backend::Recording;
    use tessera_proto::native::target_mode;

    /// A fake library: remembers what it was given, answers like the real one.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<u32>>,
        serial: AtomicU32,
        completed: AtomicU32,
        lose_after: AtomicU32,
        seen_words: Mutex<Vec<(u64, u64, u32, u64)>>,
    }

    fn fake_call(f: Arc<Fake>) -> UnixCall {
        Box::new(move |code, p| {
            f.calls.lock().unwrap().push(code);
            // SAFETY: the tests pass the block type of the entry.
            unsafe {
                match code {
                    entry::INIT => {
                        let a = &mut *p.cast::<native::InitArgs>();
                        if a.abi_version != native::ABI_VERSION {
                            return status::BAD_ABI;
                        }
                        a.pid = 77;
                        status::OK
                    }
                    entry::LIVE_INIT => {
                        let a = &mut *p.cast::<LiveInitArgs>();
                        a.device_name[..4].copy_from_slice(b"fake");
                        status::OK
                    }
                    entry::LIVE_SUBMIT => {
                        let a = &mut *p.cast::<LiveSubmitArgs>();
                        let s = f.serial.fetch_add(1, Ordering::SeqCst) + 1;
                        if f.lose_after.load(Ordering::SeqCst) != 0 && s > f.lose_after.load(Ordering::SeqCst) {
                            a.state = live_state::LOST;
                            return status::DEVICE_LOST;
                        }
                        a.serial = u64::from(s);
                        let recs = std::slice::from_raw_parts(a.recordings as *const LiveRecording, a.recording_count as usize);
                        f.seen_words.lock().unwrap().push((a.definitions_words, a.queue_words, a.recording_count, recs.iter().map(|r| r.count).sum()));
                        status::OK
                    }
                    entry::LIVE_WAIT => {
                        let a = &mut *p.cast::<LiveWaitArgs>();
                        a.completed = u64::from(f.serial.load(Ordering::SeqCst));
                        let _ = &f.completed;
                        if f.lose_after.load(Ordering::SeqCst) != 0 && a.completed > u64::from(f.lose_after.load(Ordering::SeqCst)) {
                            a.state = live_state::LOST;
                            return status::DEVICE_LOST;
                        }
                        status::OK
                    }
                    _ => status::BAD_ARGUMENT,
                }
            }
        })
    }

    #[test]
    fn connect_runs_init_then_live_init_and_names_the_device() {
        let f = Arc::new(Fake::default());
        let lib = UnixLibrary::connect_with(fake_call(f.clone()), 0x10000, 0x2000_0000, native::LIVE_WINDOW).ok().unwrap();
        assert_eq!(lib.device_name(), "fake");
        assert_eq!(*f.calls.lock().unwrap(), [entry::INIT, entry::LIVE_INIT]);
        // A library of another ABI is refused with a message.
        let bad: UnixCall = Box::new(|_, _| status::BAD_ABI);
        assert!(UnixLibrary::connect_with(bad, 0x10000, 0x10000, 0).err().unwrap().contains("INIT"));
        let refuse: UnixCall = Box::new(|code, _| if code == entry::INIT { status::OK } else { status::BAD_ARGUMENT });
        assert!(UnixLibrary::connect_with(refuse, 1, 1, 0).err().unwrap().contains("BAD_ARGUMENT"));
    }

    #[test]
    fn a_batch_crosses_with_its_pieces_and_a_serial_comes_back() {
        let f = Arc::new(Fake::default());
        let lib = UnixLibrary::connect_with(fake_call(f.clone()), 0x10000, 0x2000_0000, 0).unwrap();
        let defs = [1u64, 2, 3];
        let rec_a = [7u64; 5];
        let rec_b = [9u64; 2];
        let recs = [Recording { tag: 4, words: &rec_a }, Recording { tag: 5, words: &rec_b }];
        let queue = [8u64; 4];
        let serial = lib.submit_serial(Batch { definitions: &defs, recordings: &recs, queue: &queue }).unwrap();
        assert_eq!(serial, Some(1));
        assert_eq!(*f.seen_words.lock().unwrap(), [(3, 4, 2, 7)]);
        assert_eq!(lib.wait_completed(0, 1), Completion::Done(1));
        assert!(lib.status_line().contains("completed=1"));
    }

    #[test]
    fn a_lost_device_ends_submission_and_waiting_and_is_logged_once() {
        let f = Arc::new(Fake::default());
        f.lose_after.store(1, Ordering::SeqCst);
        let lib = UnixLibrary::connect_with(fake_call(f.clone()), 0x10000, 0x2000_0000, 0).unwrap();
        let b = || Batch { definitions: &[], recordings: &[], queue: &[] };
        assert_eq!(lib.submit_serial(b()).unwrap(), Some(1));
        assert_eq!(lib.submit_serial(b()), Err(BackendError::DeviceLost));
        // After the loss the library is not called again.
        let n = f.calls.lock().unwrap().len();
        assert_eq!(lib.submit_serial(b()), Err(BackendError::DeviceLost));
        assert_eq!(f.calls.lock().unwrap().len(), n);
        assert_eq!(lib.wait_completed(0, 1), Completion::Lost, "the wait sees the loss too");
    }

    #[test]
    fn shutdown_runs_the_entry_after_setting_the_flag_and_waits_for_calls_inside() {
        let closing = Arc::new(AtomicBool::new(false));
        let in_calls = Arc::new(AtomicU32::new(1));
        let (c2, i2) = (closing.clone(), in_calls.clone());
        // A call is inside when the shutdown starts; it leaves 30 ms later.
        let leaver = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            i2.fetch_sub(1, Ordering::SeqCst);
        });
        let seen_flag = Arc::new(AtomicBool::new(false));
        let sf = seen_flag.clone();
        let call: Arc<dyn Fn(u32, *mut c_void) -> u32 + Send + Sync> = Arc::new(move |code, _| {
            assert_eq!(code, entry::SHUTDOWN);
            sf.store(c2.load(Ordering::SeqCst), Ordering::SeqCst);
            status::OK
        });
        let t = Instant::now();
        assert_eq!(shutdown_with(&*call, &closing, &in_calls), status::OK);
        assert!(seen_flag.load(Ordering::SeqCst), "the flag was set before the entry ran");
        assert!(t.elapsed() >= Duration::from_millis(25), "waited for the call that was inside");
        assert_eq!(in_calls.load(Ordering::SeqCst), 0);
        leaver.join().unwrap();
    }

    #[test]
    fn the_title_window_tracker_sends_live_target_through_the_library() {
        use crate::window::{Hwnd, WindowHost};
        struct Host;
        impl WindowHost for Host {
            fn find(&mut self) -> Option<Hwnd> {
                Some(3)
            }
            fn exists(&mut self, _: Hwnd) -> bool {
                true
            }
            fn drawable(&mut self, _: Hwnd) -> Result<u64, String> {
                Ok(0x40_0001)
            }
            fn quiet(&mut self, _: Hwnd) -> String {
                "quiet".into()
            }
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let call: UnixCall = Box::new(move |code, p| match code {
            entry::INIT | entry::LIVE_INIT => status::OK,
            entry::LIVE_TARGET => {
                // SAFETY: the block of this entry.
                let a = unsafe { &mut *p.cast::<LiveTargetArgs>() };
                s2.lock().unwrap().push((a.mode, a.drawable));
                a.width = 640;
                a.height = 360;
                a.message[..2].copy_from_slice(b"ok");
                status::OK
            }
            _ => status::BAD_ARGUMENT,
        });
        let lib = UnixLibrary::connect_with(call, 0x10000, 0x10000, WindowMode::Title.live_flags()).unwrap().with_window(WindowMode::Title, Box::new(Host), Timing::default());
        lib.present_tick();
        assert_eq!(*seen.lock().unwrap(), [(target_mode::WINE_X11_DRAWABLE, 0x40_0001)]);
        lib.present_tick();
        assert_eq!(seen.lock().unwrap().len(), 1, "nothing is sent again while the window is unchanged");
    }

    #[test]
    fn a_disconnected_library_says_so() {
        let lib = UnixLibrary::disconnected();
        assert_eq!(lib.submit(Batch { definitions: &[], recordings: &[], queue: &[] }), Err(BackendError::NotConnected));
        assert_eq!(lib.wait_completed(0, 1), Completion::Unsupported);
    }

    #[test]
    fn the_title_range_follows_what_was_reserved_and_the_override() {
        let ((base, span), why) = title_range(0, None);
        assert_eq!((base, base + span), (0x10000, 128 << 30));
        assert!(why.starts_with("default"));
        // 100 GiB reserved: 150 GiB.
        assert_eq!(title_range(100 << 30, None).0.1 + 0x10000, 150 << 30);
        // A huge reservation is capped at 1 TiB.
        assert_eq!(title_range(900 << 30, None).0.1 + 0x10000, 1 << 40);
        assert_eq!(title_range(1, Some("0x20000:0x40000")), ((0x20000, 0x40000), "TESSERA_TITLE_RANGE"));
        assert_eq!(title_range(1, Some("65536:1048576")).0, (65536, 1048576));
        // A bad override falls back to the derived range.
        assert_eq!(title_range(0, Some("nonsense")).0, title_range(0, None).0);
        assert_eq!(title_range(0, Some("0x10001:0x10000")).0, title_range(0, None).0);
    }
}
