//! Timing wrappers for the title's own waits: `Sleep`, `SleepEx`, `WaitForSingleObject(Ex)`, `WaitForMultipleObjects(Ex)`,
//! `SignalObjectAndWait`, `WaitOnAddress` and `SwitchToThread`. The HLE passes these through to the host, so nothing of ours sees
//! them; a wrapper bound in their place adds the time the call took to the ledger under `kernel32 <name>`, on the calling thread,
//! and calls the real function with the same arguments. That splits "the presenting thread was waiting in the title's own
//! `Sleep` or `WaitForSingleObject`" from "it was computing" in the ledger's unaccounted figure.
//!
//! A wait with a time-out of 0 is a poll: it is passed straight through, not counted (a title may poll thousands of times a
//! frame). `TESSERA_WAIT_LEDGER=0` binds the real functions (no wrappers). Costs a call through one more pointer and two clock
//! reads for each wait that can block.
//!
//! With `TESSERA_SIGNAL_LOG=1` the signalling side is wrapped as well (`SetEvent`, `ReleaseSemaphore`, `ReleaseMutex`,
//! `WakeByAddressSingle`, `WakeByAddressAll`, and the signal half of `SignalObjectAndWait`), and the waits above tell
//! `tessera_shim::signals` which handles the presenting thread blocks on. The wrappers are bound only with the switch on.
//!
//! shortcut: a wrapper replaces the address the title's import table holds, so a title that compares it with the address from
//! `GetProcAddress` would see them differ. Nothing in VIctory's census does.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use tessera_shim::ledger::{on_presenter, sleep_class, span, wait_class, wait_span};
use tessera_shim::signals;

fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("TESSERA_WAIT_LEDGER").is_ok_and(|v| v.trim() == "0"))
}

/// Makes a wrapper module: `REAL` holds the host's function, `ours` times the call. `$poll` is true for a call that cannot block.
/// `$key` (what is waited on, as a number; 0 for nothing) and `$class` (a ledger class) are evaluated only on the presenting
/// thread, which keeps the per-handle detail; every other thread only asks `on_presenter()` (a relaxed load and a thread-local
/// read, a few nanoseconds). A poll on the presenting thread is timed into the detail only, not into the spans.
macro_rules! wrapper {
    ($module:ident, $label:literal, fn($($arg:ident: $ty:ty),*) -> $ret:ty, poll = $poll:expr, key = $key:expr, class = $class:expr, watch = $watch:expr, pre = $pre:expr) => {
        mod $module {
            use super::*;
            pub(super) static REAL: AtomicUsize = AtomicUsize::new(0);
            pub(super) extern "system" fn ours($($arg: $ty),*) -> $ret {
                // SAFETY: `REAL` was stored from the host's export of the function with exactly this signature before this
                // wrapper's address was handed out.
                let real: extern "system" fn($($ty),*) -> $ret = unsafe { std::mem::transmute(REAL.load(Relaxed)) };
                let polling = $poll;
                if signals::enabled() {
                    $pre
                }
                if on_presenter() {
                    if !polling && signals::enabled() {
                        $watch
                    }
                    let _timed = wait_span(concat!("kernel32 ", $label), $key, $class, polling);
                    return real($($arg),*);
                }
                if polling {
                    return real($($arg),*);
                }
                let _timed = span(concat!("kernel32 ", $label));
                real($($arg),*)
            }
        }
    };
}

/// The key of a wait on several handles: the first handle's value, and the count in the bits above bit 40.
fn many_key(count: u32, handles: *const *mut c_void) -> usize {
    let first = if handles.is_null() || count == 0 {
        0
    } else {
        // SAFETY: the title passes `count` handles; the first is read like the real call reads it.
        unsafe { *handles as usize }
    };
    first | ((count.min(255) as usize) << 40)
}

wrapper!(sleep, "Sleep", fn(ms: u32) -> (), poll = ms == 0, key = 0, class = sleep_class(ms), watch = (), pre = ());
wrapper!(sleep_ex, "SleepEx", fn(ms: u32, alertable: i32) -> u32, poll = ms == 0 && alertable == 0, key = 0, class = sleep_class(ms), watch = (), pre = ());
wrapper!(wait_one, "WaitForSingleObject", fn(handle: *mut c_void, ms: u32) -> u32, poll = ms == 0, key = handle as usize, class = wait_class(ms), watch = signals::watch(handle as usize), pre = ());
wrapper!(wait_one_ex, "WaitForSingleObjectEx", fn(handle: *mut c_void, ms: u32, alertable: i32) -> u32, poll = ms == 0 && alertable == 0, key = handle as usize, class = wait_class(ms), watch = signals::watch(handle as usize), pre = ());
wrapper!(wait_many, "WaitForMultipleObjects", fn(count: u32, handles: *const *mut c_void, all: i32, ms: u32) -> u32, poll = ms == 0, key = many_key(count, handles), class = wait_class(ms), watch = unsafe { signals::watch_many(count, handles) }, pre = ());
wrapper!(wait_many_ex, "WaitForMultipleObjectsEx", fn(count: u32, handles: *const *mut c_void, all: i32, ms: u32, alertable: i32) -> u32, poll = ms == 0 && alertable == 0, key = many_key(count, handles), class = wait_class(ms), watch = unsafe { signals::watch_many(count, handles) }, pre = ());
wrapper!(signal_and_wait, "SignalObjectAndWait", fn(signal: *mut c_void, wait: *mut c_void, ms: u32, alertable: i32) -> u32, poll = ms == 0 && alertable == 0, key = wait as usize, class = wait_class(ms), watch = signals::watch(wait as usize), pre = signals::signalled("SignalObjectAndWait", signal as usize));
wrapper!(wait_on_address, "WaitOnAddress", fn(address: *const c_void, compare: *const c_void, size: usize, ms: u32) -> i32, poll = ms == 0, key = address as usize, class = wait_class(ms), watch = signals::watch(address as usize), pre = ());
wrapper!(switch_to_thread, "SwitchToThread", fn() -> i32, poll = false, key = 0, class = 1, watch = (), pre = ());

/// Makes a wrapper module for a call that signals: before the real call, `signals::signalled` is told which thread signals
/// what. Bound only with `TESSERA_SIGNAL_LOG=1` (see `tessera_shim::signals`).
macro_rules! signaller {
    ($module:ident, $label:literal, fn($($arg:ident: $ty:ty),*) -> $ret:ty, handle = $handle:expr) => {
        mod $module {
            use super::*;
            pub(super) static REAL: AtomicUsize = AtomicUsize::new(0);
            pub(super) extern "system" fn ours($($arg: $ty),*) -> $ret {
                // SAFETY: `REAL` was stored from the host's export of the function with exactly this signature before this
                // wrapper's address was handed out.
                let real: extern "system" fn($($ty),*) -> $ret = unsafe { std::mem::transmute(REAL.load(Relaxed)) };
                signals::signalled($label, $handle);
                real($($arg),*)
            }
        }
    };
}

signaller!(set_event, "SetEvent", fn(handle: *mut c_void) -> i32, handle = handle as usize);
signaller!(release_semaphore, "ReleaseSemaphore", fn(handle: *mut c_void, count: i32, previous: *mut i32) -> i32, handle = handle as usize);
signaller!(release_mutex, "ReleaseMutex", fn(handle: *mut c_void) -> i32, handle = handle as usize);
signaller!(wake_single, "WakeByAddressSingle", fn(address: *const c_void) -> (), handle = address as usize);
signaller!(wake_all, "WakeByAddressAll", fn(address: *const c_void) -> (), handle = address as usize);

fn install(real: &AtomicUsize, address: usize, ours: usize) -> usize {
    if address == 0 || !enabled() {
        return address;
    }
    real.store(address, Relaxed);
    ours
}

/// Like `install`, for the signalling calls: bound only when the signal log is on.
fn install_signaller(real: &AtomicUsize, address: usize, ours: usize) -> usize {
    if address == 0 || !signals::enabled() {
        return address;
    }
    real.store(address, Relaxed);
    ours
}

/// The address the title's import `name` is bound to: a timing wrapper around `address` for a wait, else `address`.
pub fn wrap(name: &str, address: usize) -> usize {
    match name {
        "Sleep" => install(&sleep::REAL, address, sleep::ours as *const () as usize),
        "SleepEx" => install(&sleep_ex::REAL, address, sleep_ex::ours as *const () as usize),
        "WaitForSingleObject" => install(&wait_one::REAL, address, wait_one::ours as *const () as usize),
        "WaitForSingleObjectEx" => install(&wait_one_ex::REAL, address, wait_one_ex::ours as *const () as usize),
        "WaitForMultipleObjects" => install(&wait_many::REAL, address, wait_many::ours as *const () as usize),
        "WaitForMultipleObjectsEx" => install(&wait_many_ex::REAL, address, wait_many_ex::ours as *const () as usize),
        "SignalObjectAndWait" => install(&signal_and_wait::REAL, address, signal_and_wait::ours as *const () as usize),
        "WaitOnAddress" => install(&wait_on_address::REAL, address, wait_on_address::ours as *const () as usize),
        "SetEvent" => install_signaller(&set_event::REAL, address, set_event::ours as *const () as usize),
        "ReleaseSemaphore" => install_signaller(&release_semaphore::REAL, address, release_semaphore::ours as *const () as usize),
        "ReleaseMutex" => install_signaller(&release_mutex::REAL, address, release_mutex::ours as *const () as usize),
        "WakeByAddressSingle" => install_signaller(&wake_single::REAL, address, wake_single::ours as *const () as usize),
        "WakeByAddressAll" => install_signaller(&wake_all::REAL, address, wake_all::ours as *const () as usize),
        "SwitchToThread" =>install(&switch_to_thread::REAL, address, switch_to_thread::ours as *const () as usize),
        _ => address,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    extern "system" fn fake_sleep(ms: u32) {
        std::thread::sleep(Duration::from_millis(u64::from(ms)));
    }

    extern "system" fn fake_wait(_: *mut c_void, ms: u32) -> u32 {
        std::thread::sleep(Duration::from_millis(u64::from(ms)));
        0x102
    }

    #[test]
    fn a_wait_is_timed_under_its_name_and_a_poll_is_not() {
        let ours = wrap("Sleep", fake_sleep as *const () as usize);
        assert_ne!(ours, fake_sleep as *const () as usize, "wrapped");
        // SAFETY: `ours` is the wrapper made for `fn(u32)`.
        let call: extern "system" fn(u32) = unsafe { std::mem::transmute(ours) };
        call(0);
        assert_eq!(tessera_shim::ledger::this_thread_span("kernel32 Sleep"), None, "a poll is passed through");
        call(8);
        let (ns, calls) = tessera_shim::ledger::this_thread_span("kernel32 Sleep").unwrap();
        assert_eq!(calls, 1);
        assert!(ns >= 7_000_000, "{ns}");

        let ours = wrap("WaitForSingleObject", fake_wait as *const () as usize);
        // SAFETY: the wrapper made for `fn(*mut c_void, u32) -> u32`.
        let call: extern "system" fn(*mut c_void, u32) -> u32 = unsafe { std::mem::transmute(ours) };
        assert_eq!(call(std::ptr::null_mut(), 3), 0x102, "the real result comes back");
        assert!(tessera_shim::ledger::this_thread_span("kernel32 WaitForSingleObject").is_some());
        assert!(tessera_shim::ledger::this_thread_waits().is_empty(), "not the presenting thread: no detail");

        tessera_shim::ledger::become_presenter();
        assert_eq!(call(0x1c4 as *mut c_void, 2), 0x102);
        assert_eq!(call(0x1c4 as *mut c_void, 0), 0x102, "a poll");
        let sleep_call: extern "system" fn(u32) = unsafe { std::mem::transmute(wrap("Sleep", fake_sleep as *const () as usize)) };
        sleep_call(3);
        let waits = tessera_shim::ledger::this_thread_waits();
        // (kind, handle index, class, ns, calls): class 0 is a zero time-out, 1 finite, 5 a Sleep of 2 to 4 ms.
        let wait = waits.iter().find(|w| w.0 == "kernel32 WaitForSingleObject" && w.2 == 1).expect("the finite wait");
        assert_eq!((wait.1, wait.4), (0, 1));
        assert!(wait.3 >= 1_500_000, "{}", wait.3);
        let poll = waits.iter().find(|w| w.2 == 0).expect("the poll is in the detail");
        assert_eq!((poll.1, poll.4), (0, 1), "same handle, same index");
        assert!(waits.iter().any(|w| w.0 == "kernel32 Sleep" && w.2 == 5 && w.1 == u32::MAX));
        let spans = tessera_shim::ledger::this_thread_span("kernel32 WaitForSingleObject").unwrap();
        assert_eq!(spans.1, 2, "the first call, no detail, and the finite one; the poll is no span");
        assert_eq!(wrap("memcpy", 0x1234), 0x1234, "other imports are left as they are");
        assert_eq!(wrap("Sleep", 0), 0, "an unresolved import stays unresolved");
    }
}
