//! Who signals the handles the presenting thread waits on. A diagnostic, off unless `TESSERA_SIGNAL_LOG=1`.
//!
//! Three inputs. The facade's wait wrappers call [`watch`] for each handle the presenting thread blocks on. The facade's wrappers
//! of `SetEvent`, `ReleaseSemaphore`, `ReleaseMutex`, `WakeByAddressSingle`, `WakeByAddressAll` and `SignalObjectAndWait` call
//! [`signalled`] with the calling thread. The shim's fences call [`armed`] when the title arms an event with
//! `SetEventOnCompletion` and [`signalled`] (kind `fence SetEvent`) when a fence sets it. Only handles that are watched or were
//! armed through a fence are kept.
//!
//! Once per ledger period (60 Presents), [`report`] writes one line for each watched handle and empties the period's counts:
//!
//! `tessera-shim: signal log: at=<s>s h=<handle hex, low 40 bits> waits=<presenter waits> fence_event=<no|yes arms=<n> last_wanted=<v>> signals=<none | kind thr=<ledger id>[ presenter] os=<tid> in=<scope> x<count>, ...> total_signals=<since start>`
//!
//! `thr` is the ledger's small thread number (`ledger::thread_id`); `os` is the Windows thread id; `in` is the shim scope the
//! signalling thread was in (`none` when it was in no timed scope, which is the usual case for the title's own threads).
//!
//! shortcut: only calls that go through the import table of the title or of the vendored HLE are seen. A signal made inside Wine
//! (a thread pool, an overlapped completion, `NtSetEvent` from another DLL) or by the host's own code is not. A handle that is
//! signalled with no signaller listed in a period was signalled by something not hooked, or not at all.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;

/// Watched handles kept; later ones are ignored.
const MAX_WATCHED: usize = 256;
/// Distinct signallers kept for one handle in one period; the rest are counted in `other`.
const MAX_SIGNALLERS: usize = 12;
/// `SetEventOnCompletion` arms written out one by one; later ones are only counted.
const ARMS_LOGGED: u32 = 24;
/// Lines of one report.
const MAX_LINES: usize = 40;

/// True with `TESSERA_SIGNAL_LOG=1`.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("TESSERA_SIGNAL_LOG").is_ok_and(|v| v.trim() == "1"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Signaller {
    kind: &'static str,
    thread: usize,
    os_thread: u32,
    scope: &'static str,
    count: u64,
}

#[derive(Default)]
struct Handle {
    waits: u64,
    signallers: Vec<Signaller>,
    other: u64,
    total: u64,
    arms: u64,
    last_wanted: u64,
}

#[derive(Default)]
pub(crate) struct Log {
    handles: HashMap<usize, Handle>,
    arms_logged: u32,
}

impl Log {
    fn watch(&mut self, handle: usize) {
        if handle == 0 {
            return;
        }
        if self.handles.len() >= MAX_WATCHED && !self.handles.contains_key(&handle) {
            return;
        }
        let h = self.handles.entry(handle).or_default();
        h.waits += 1;
    }

    fn signalled(&mut self, kind: &'static str, handle: usize, thread: usize, os_thread: u32, scope: &'static str) {
        let Some(h) = self.handles.get_mut(&handle) else { return };
        h.total += 1;
        if let Some(s) = h.signallers.iter_mut().find(|s| s.kind == kind && s.thread == thread && s.scope == scope) {
            s.count += 1;
        } else if h.signallers.len() < MAX_SIGNALLERS {
            h.signallers.push(Signaller { kind, thread, os_thread, scope, count: 1 });
        } else {
            h.other += 1;
        }
    }

    /// Notes an event armed through a fence; true when this arm should be written out as a line.
    fn armed(&mut self, event: usize, wanted: u64) -> bool {
        if self.handles.len() >= MAX_WATCHED && !self.handles.contains_key(&event) {
            return false;
        }
        let h = self.handles.entry(event).or_default();
        h.arms += 1;
        h.last_wanted = wanted;
        if self.arms_logged < ARMS_LOGGED {
            self.arms_logged += 1;
            return true;
        }
        false
    }

    /// The report lines for the period under way, and empties the period's counts. Handles that were only armed (never waited on
    /// by the presenting thread) and had no signal are left out.
    fn report(&mut self, at_s: f64, presenter: usize) -> Vec<String> {
        let mut keys: Vec<usize> = self.handles.keys().copied().collect();
        keys.sort_unstable();
        let mut lines = Vec::new();
        for key in keys {
            let h = self.handles.get_mut(&key).expect("key came from the map");
            if h.waits == 0 && h.signallers.is_empty() && h.other == 0 {
                continue;
            }
            if lines.len() >= MAX_LINES {
                break;
            }
            h.signallers.sort_by_key(|s| std::cmp::Reverse(s.count));
            let signals = if h.signallers.is_empty() && h.other == 0 {
                "none".to_string()
            } else {
                let mut parts: Vec<String> = h
                    .signallers
                    .iter()
                    .map(|s| {
                        format!(
                            "{} thr={}{} os={} in={} x{}",
                            s.kind,
                            s.thread,
                            if s.thread == presenter { " presenter" } else { "" },
                            s.os_thread,
                            s.scope,
                            s.count
                        )
                    })
                    .collect();
                if h.other > 0 {
                    parts.push(format!("other signallers x{}", h.other));
                }
                parts.join(", ")
            };
            lines.push(format!(
                "tessera-shim: signal log: at={at_s:.1}s h={:#x} waits={} fence_event={} signals={signals} total_signals={}",
                key & 0xff_ffff_ffff,
                h.waits,
                if h.arms == 0 { "no".to_string() } else { format!("yes arms={} last_wanted={}", h.arms, h.last_wanted) },
                h.total
            ));
            h.waits = 0;
            h.signallers.clear();
            h.other = 0;
        }
        lines
    }
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);

fn with_log<R>(f: impl FnOnce(&mut Log) -> R) -> R {
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Log::default))
}

/// The presenting thread is about to block on `handle` (or on an address for `WaitOnAddress`).
pub fn watch(handle: usize) {
    if enabled() {
        with_log(|l| l.watch(handle));
    }
}

/// The presenting thread is about to block on the `count` handles at `handles`.
///
/// # Safety
/// `handles` must be readable for `count` pointers, as the real `WaitForMultipleObjects` requires.
pub unsafe fn watch_many(count: u32, handles: *const *mut c_void) {
    if !enabled() || handles.is_null() {
        return;
    }
    with_log(|l| {
        for i in 0..count.min(64) as usize {
            // SAFETY: the caller guarantees `count` readable entries.
            l.watch(unsafe { *handles.add(i) } as usize);
        }
    });
}

/// The calling thread signalled `handle` with the API `kind`.
pub fn signalled(kind: &'static str, handle: usize) {
    if enabled() {
        let (thread, scope) = (crate::ledger::thread_id(), crate::ledger::current_scope_name());
        let os = os_thread_id();
        with_log(|l| l.signalled(kind, handle, thread, os, scope));
    }
}

/// An event armed through `SetEventOnCompletion` on the fence whose value is at `fence`; `outcome` says what happened.
pub(crate) fn armed(event: usize, fence: u64, wanted: u64, outcome: &str) {
    if !enabled() {
        return;
    }
    if with_log(|l| l.armed(event, wanted)) {
        crate::log::shim_log!(
            "tessera-shim: signal log: SetEventOnCompletion event={:#x} fence={fence:#x} wanted={wanted} -> {outcome} (thr={} os={})",
            event & 0xff_ffff_ffff,
            crate::ledger::thread_id(),
            os_thread_id()
        );
    }
}

/// Writes the period's lines (called by the ledger once per period).
pub(crate) fn report() {
    if !enabled() {
        return;
    }
    let at = crate::diag::now_ms() as f64 / 1e3;
    let presenter = crate::ledger::presenter_id();
    for line in with_log(|l| l.report(at, presenter)) {
        crate::log::emit(&line);
    }
}

#[cfg(windows)]
fn os_thread_id() -> u32 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    // SAFETY: a plain call without arguments.
    unsafe { GetCurrentThreadId() }
}

#[cfg(not(windows))]
fn os_thread_id() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_are_kept_for_watched_handles_only_and_reported_by_signaller() {
        let mut log = Log::default();
        log.watch(0x1c4);
        log.watch(0x1c4);
        log.signalled("SetEvent", 0x1c4, 7, 100, "none");
        log.signalled("SetEvent", 0x1c4, 7, 100, "none");
        log.signalled("fence SetEvent", 0x1c4, 3, 90, "Execute");
        log.signalled("SetEvent", 0x999, 7, 100, "none");
        assert!(log.armed(0x1c4, 12));
        let lines = log.report(1.5, 7);
        assert_eq!(lines.len(), 1, "{lines:?}");
        let line = &lines[0];
        assert!(line.contains("h=0x1c4 waits=2 fence_event=yes arms=1 last_wanted=12"), "{line}");
        assert!(line.contains("SetEvent thr=7 presenter os=100 in=none x2"), "{line}");
        assert!(line.contains("fence SetEvent thr=3 os=90 in=Execute x1"), "{line}");
        assert!(line.ends_with("total_signals=3"), "{line}");
        // The period is empty now; the totals and arms stay.
        assert!(log.report(2.0, 7).is_empty());
        log.watch(0x1c4);
        let again = log.report(3.0, 7);
        assert!(again[0].contains("waits=1 fence_event=yes arms=1") && again[0].contains("signals=none"), "{again:?}");
        assert!(again[0].ends_with("total_signals=3"), "{again:?}");
    }

    #[test]
    fn arms_are_written_out_a_limited_number_of_times() {
        let mut log = Log::default();
        let written = (0..100usize).filter(|i| log.armed(0x1000 + i, 1)).count();
        assert_eq!(written, ARMS_LOGGED as usize);
    }

    #[test]
    fn extra_signallers_are_counted_together() {
        let mut log = Log::default();
        log.watch(5);
        for t in 0..20 {
            log.signalled("SetEvent", 5, t, 0, "none");
        }
        let line = log.report(0.0, 0).remove(0);
        assert!(line.contains("other signallers x8"), "{line}");
    }
}
