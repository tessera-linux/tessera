//! The title's own window as the place the pictures go (`docs/research/22-wine-window.md` option (b2),
//! `docs/research/27-one-window.md`).
//!
//! The title creates its window through the HLE (`CreateWindowExW` in `vendor/victory-hle/src/modules/lifecycle.rs`), which
//! offers no accessor. The shim finds it the way any Windows program can: the visible, unowned top-level window of this
//! process with the largest area. Wine's X11 driver answers `ExtEscape(GetDC(hwnd), X11DRV_ESCAPE = 6789, {code =
//! X11DRV_GET_DRAWABLE = 1})` with the window's X11 id; the shim hands that id to the native renderer (`LIVE_TARGET`), which
//! makes its own xcb connection and Vulkan surface on it.
//!
//! [`Tracker`] is the state machine: it is called at every `Present` of the title (cheap: it works at most every
//! [`Timing::poll`]), finds the window, asks for the drawable, sends the target, notices when the window is gone or its X11
//! window was replaced, and falls back to a window of our own with a log line when the drawable cannot be had. The system
//! calls are behind [`WindowHost`] so the state machine is tested on Linux with a fake.

use std::time::{Duration, Instant};

use tessera_proto::native::{WindowMode, target_mode};

use crate::log::shim_log;

/// The window of the title, an opaque handle (an `HWND`).
pub type Hwnd = u64;

/// What the system can say about windows. Implemented over user32 and gdi32 on Windows ([`SystemHost`]).
pub trait WindowHost: Send {
    /// The title's window: visible, top-level, unowned, of this process; the largest if there are several.
    fn find(&mut self) -> Option<Hwnd>;
    /// The window still exists.
    fn exists(&mut self, hwnd: Hwnd) -> bool;
    /// The X11 window id of `hwnd` (the size of its client rectangle too), or why there is none.
    fn drawable(&mut self, hwnd: Hwnd) -> Result<u64, String>;
    /// Stops Wine from painting a background over our picture: the window class gets no background brush. The text says what
    /// was done (for the log).
    fn quiet(&mut self, hwnd: Hwnd) -> String;
}

/// A `LIVE_TARGET` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetCmd {
    /// A [`target_mode`] value.
    pub mode: u32,
    /// The X11 window id for [`target_mode::WINE_X11_DRAWABLE`].
    pub drawable: u64,
}

/// What the native library answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetReply {
    /// The entry's status (0 is OK).
    pub status: u32,
    /// The swapchain size, `(0, 0)` with none.
    pub size: (u32, u32),
    /// The library's text.
    pub message: String,
}

/// How often and for how long things are tried.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// The least time between two looks at the window.
    pub poll: Duration,
    /// Without a window of the title after this long, a window of our own is used.
    pub find_timeout: Duration,
    /// With a window but no X11 id after this long, a window of our own is used.
    pub drawable_timeout: Duration,
    /// Between two looks at a window that already has a target.
    pub recheck: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { poll: Duration::from_millis(100), find_timeout: Duration::from_secs(20), drawable_timeout: Duration::from_secs(3), recheck: Duration::from_millis(250) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// No target yet (or the window went away): looking for the window since `since`.
    Looking { since: Instant },
    /// The window is there, its X11 id is not yet (the X window is made when the window is shown).
    NoDrawable { hwnd: Hwnd, since: Instant },
    /// The pictures go to `drawable` of `hwnd`.
    Active { hwnd: Hwnd, drawable: u64 },
    /// A window of our own shows the pictures; nothing more is done.
    OwnWindow,
    /// A target request failed for a reason that a retry would not change.
    GaveUp,
}

/// The state machine behind [`WindowMode::Title`].
pub struct Tracker {
    mode: WindowMode,
    host: Box<dyn WindowHost>,
    timing: Timing,
    state: Option<State>,
    last_look: Option<Instant>,
    /// Targets sent, for the log and the tests.
    pub sent: u32,
    /// Times a window was made quiet.
    pub quieted: u32,
}

impl Tracker {
    /// A tracker for `mode`. Only [`WindowMode::Title`] ever does anything.
    pub fn new(mode: WindowMode, host: Box<dyn WindowHost>, timing: Timing) -> Tracker {
        Tracker { mode, host, timing, state: None, last_look: None, sent: 0, quieted: 0 }
    }

    /// True when the tracker has settled on a window of our own or has given up (no more calls do anything).
    pub fn finished(&self) -> bool {
        self.mode != WindowMode::Title || matches!(self.state, Some(State::OwnWindow | State::GaveUp))
    }

    /// The title presented a picture. `send` makes a `LIVE_TARGET` call.
    pub fn on_present(&mut self, now: Instant, send: &mut dyn FnMut(TargetCmd) -> TargetReply) {
        if self.finished() {
            return;
        }
        let state = *self.state.get_or_insert(State::Looking { since: now });
        let gap = if matches!(state, State::Active { .. }) { self.timing.recheck } else { self.timing.poll };
        if self.last_look.is_some_and(|t| now.duration_since(t) < gap) {
            return;
        }
        self.last_look = Some(now);
        match state {
            State::Looking { since } => match self.host.find() {
                Some(hwnd) => {
                    shim_log!("tessera-shim: the title's window is {hwnd:#x}");
                    self.state = Some(State::NoDrawable { hwnd, since: now });
                    self.try_drawable(now, hwnd, now, send);
                }
                None if now.duration_since(since) >= self.timing.find_timeout => {
                    self.fall_back(send, &format!("no window of the title appeared within {:?}", self.timing.find_timeout));
                }
                None => {}
            },
            State::NoDrawable { hwnd, since } => {
                if !self.host.exists(hwnd) {
                    self.state = Some(State::Looking { since: now });
                } else {
                    self.try_drawable(now, hwnd, since, send);
                }
            }
            State::Active { hwnd, drawable } => {
                if !self.host.exists(hwnd) {
                    shim_log!("tessera-shim: the title's window {hwnd:#x} is gone; the pictures are not shown until it comes back");
                    let _ = self.send(send, TargetCmd { mode: target_mode::OFF, drawable: 0 });
                    self.state = Some(State::Looking { since: now });
                    return;
                }
                // Wine replaces the X11 window of an HWND now and then (a style change, fullscreen): follow it.
                match self.host.drawable(hwnd) {
                    Ok(d) if d != drawable => {
                        shim_log!("tessera-shim: the X11 window of {hwnd:#x} changed from {drawable:#x} to {d:#x}");
                        self.try_drawable(now, hwnd, now, send);
                    }
                    _ => {}
                }
            }
            State::OwnWindow | State::GaveUp => {}
        }
    }

    fn send(&mut self, send: &mut dyn FnMut(TargetCmd) -> TargetReply, cmd: TargetCmd) -> TargetReply {
        self.sent += 1;
        send(cmd)
    }

    fn try_drawable(&mut self, now: Instant, hwnd: Hwnd, since: Instant, send: &mut dyn FnMut(TargetCmd) -> TargetReply) {
        match self.host.drawable(hwnd) {
            Ok(drawable) => {
                self.quieted += 1;
                let what = self.host.quiet(hwnd);
                shim_log!("tessera-shim: window {hwnd:#x}: X11 drawable {drawable:#x}; {what}");
                let r = self.send(send, TargetCmd { mode: target_mode::WINE_X11_DRAWABLE, drawable });
                if r.status == 0 {
                    shim_log!("tessera-shim: the pictures go to the title's window ({}x{}): {}", r.size.0, r.size.1, r.message);
                    self.state = Some(State::Active { hwnd, drawable });
                } else {
                    self.fall_back(send, &format!("the native renderer could not show on X11 window {drawable:#x} (status {}): {}", r.status, r.message));
                }
            }
            Err(why) => {
                if now.duration_since(since) >= self.timing.drawable_timeout {
                    self.fall_back(send, &format!("no X11 drawable for window {hwnd:#x} after {:?}: {why}", self.timing.drawable_timeout));
                } else {
                    self.state = Some(State::NoDrawable { hwnd, since });
                }
            }
        }
    }

    /// Gives up the title's window: a window of our own takes the pictures.
    fn fall_back(&mut self, send: &mut dyn FnMut(TargetCmd) -> TargetReply, why: &str) {
        shim_log!("tessera-shim: WINDOW=title falls back to a window of our own: {why}");
        let r = self.send(send, TargetCmd { mode: target_mode::OWN_WINDOW, drawable: 0 });
        if r.status == 0 {
            shim_log!("tessera-shim: own window: {}", r.message);
            self.state = Some(State::OwnWindow);
        } else {
            shim_log!("tessera-shim: the own window failed too (status {}): {}; no window", r.status, r.message);
            self.state = Some(State::GaveUp);
        }
    }
}

#[cfg(windows)]
pub use system::SystemHost;

#[cfg(windows)]
mod system {
    use super::*;
    use std::ffi::c_void;

    type Bool = i32;
    type EnumProc = unsafe extern "system" fn(*mut c_void, isize) -> Bool;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(proc: EnumProc, param: isize) -> Bool;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: *mut c_void) -> Bool;
        fn IsWindow(hwnd: *mut c_void) -> Bool;
        fn GetWindow(hwnd: *mut c_void, cmd: u32) -> *mut c_void;
        fn GetClientRect(hwnd: *mut c_void, rect: *mut [i32; 4]) -> Bool;
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, dc: *mut c_void) -> i32;
        fn SetClassLongPtrW(hwnd: *mut c_void, index: i32, value: isize) -> usize;
        fn GetClassLongPtrW(hwnd: *mut c_void, index: i32) -> usize;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn ExtEscape(dc: *mut c_void, escape: i32, in_len: i32, in_data: *const u8, out_len: i32, out_data: *mut u8) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    const GW_OWNER: u32 = 4;
    const GCLP_HBRBACKGROUND: i32 = -10;
    /// `X11DRV_ESCAPE` (winex11.drv, `x11drv.h`) and its code `X11DRV_GET_DRAWABLE`.
    const X11DRV_ESCAPE: i32 = 6789;
    const X11DRV_GET_DRAWABLE: i32 = 1;

    /// `struct x11drv_escape_get_drawable`: `{ int code; Drawable drawable; RECT dc_rect; }`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct GetDrawable {
        code: i32,
        drawable: u64,
        dc_rect: [i32; 4],
    }
    const _: () = assert!(size_of::<GetDrawable>() == 32);

    struct Search {
        pid: u32,
        best: *mut c_void,
        area: i64,
    }

    unsafe extern "system" fn visit(hwnd: *mut c_void, param: isize) -> Bool {
        // SAFETY: `param` is the address of the `Search` that `find` keeps alive through the `EnumWindows` call.
        let s = unsafe { &mut *(param as *mut Search) };
        let mut pid = 0u32;
        // SAFETY: plain window queries on a handle the system just gave.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != s.pid || IsWindowVisible(hwnd) == 0 || !GetWindow(hwnd, GW_OWNER).is_null() {
                return 1;
            }
            let mut r = [0i32; 4];
            if GetClientRect(hwnd, &mut r) == 0 {
                return 1;
            }
            let area = i64::from(r[2] - r[0]) * i64::from(r[3] - r[1]);
            if area > s.area {
                s.area = area;
                s.best = hwnd;
            }
        }
        1
    }

    /// The window calls over user32 and gdi32.
    #[derive(Default)]
    pub struct SystemHost;

    // SAFETY: the host holds no state; the calls it makes are thread-safe system calls.
    unsafe impl Send for SystemHost {}

    impl WindowHost for SystemHost {
        fn find(&mut self) -> Option<Hwnd> {
            // SAFETY: `search` outlives the call; the callback only reads window properties.
            unsafe {
                let mut search = Search { pid: GetCurrentProcessId(), best: std::ptr::null_mut(), area: 0 };
                EnumWindows(visit, (&raw mut search) as isize);
                (!search.best.is_null()).then_some(search.best as Hwnd)
            }
        }

        fn exists(&mut self, hwnd: Hwnd) -> bool {
            // SAFETY: a plain query; a stale handle answers false.
            unsafe { IsWindow(hwnd as *mut c_void) != 0 }
        }

        fn drawable(&mut self, hwnd: Hwnd) -> Result<u64, String> {
            // `TESSERA_WINDOW_FORCE_FAIL=drawable` makes the answer fail (the test of the fallback to a window of our own).
            if std::env::var("TESSERA_WINDOW_FORCE_FAIL").is_ok_and(|v| v.trim() == "drawable") {
                return Err("TESSERA_WINDOW_FORCE_FAIL=drawable".into());
            }
            // SAFETY: the DC is released on every path; the escape block has the layout of winex11's.
            unsafe {
                let dc = GetDC(hwnd as *mut c_void);
                if dc.is_null() {
                    return Err("GetDC returned no device context".into());
                }
                let input = GetDrawable { code: X11DRV_GET_DRAWABLE, ..Default::default() };
                let mut out = GetDrawable::default();
                let n = ExtEscape(dc, X11DRV_ESCAPE, size_of::<GetDrawable>() as i32, (&raw const input).cast(), size_of::<GetDrawable>() as i32, (&raw mut out).cast());
                ReleaseDC(hwnd as *mut c_void, dc);
                if n <= 0 {
                    return Err(format!("ExtEscape(X11DRV_ESCAPE) answered {n}: the Wine graphics driver is not winex11"));
                }
                if out.drawable == 0 {
                    return Err("winex11 gave drawable 0 (the X window is not made yet)".into());
                }
                Ok(out.drawable)
            }
        }

        fn quiet(&mut self, hwnd: Hwnd) -> String {
            // `TESSERA_WINDOW_QUIET=0` leaves the class alone (the control of the Wine self-test).
            if std::env::var("TESSERA_WINDOW_QUIET").is_ok_and(|v| v.trim() == "0") {
                return "TESSERA_WINDOW_QUIET=0: the class background brush is left alone".into();
            }
            // SAFETY: class attribute calls on a window of this process.
            unsafe {
                let before = GetClassLongPtrW(hwnd as *mut c_void, GCLP_HBRBACKGROUND);
                SetClassLongPtrW(hwnd as *mut c_void, GCLP_HBRBACKGROUND, 0);
                format!("class background brush {before:#x} set to none")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct World {
        hwnd: Option<Hwnd>,
        alive: bool,
        drawable: Option<u64>,
        quieted: u32,
    }

    struct Fake(Arc<Mutex<World>>);

    impl WindowHost for Fake {
        fn find(&mut self) -> Option<Hwnd> {
            self.0.lock().unwrap().hwnd
        }
        fn exists(&mut self, _: Hwnd) -> bool {
            self.0.lock().unwrap().alive
        }
        fn drawable(&mut self, _: Hwnd) -> Result<u64, String> {
            self.0.lock().unwrap().drawable.ok_or_else(|| "no drawable".to_string())
        }
        fn quiet(&mut self, _: Hwnd) -> String {
            self.0.lock().unwrap().quieted += 1;
            "quiet".into()
        }
    }

    fn setup(mode: WindowMode) -> (Tracker, Arc<Mutex<World>>) {
        let w = Arc::new(Mutex::new(World::default()));
        let t = Tracker::new(mode, Box::new(Fake(w.clone())), Timing { poll: Duration::from_millis(10), find_timeout: Duration::from_secs(1), drawable_timeout: Duration::from_millis(500), recheck: Duration::from_millis(10) });
        (t, w)
    }

    fn ok() -> TargetReply {
        TargetReply { status: 0, size: (800, 600), message: "up".into() }
    }

    #[test]
    fn a_window_with_a_drawable_gets_an_x11_target_once_and_is_made_quiet() {
        let (mut t, w) = setup(WindowMode::Title);
        let log = Mutex::new(Vec::new());
        let mut send = |c: TargetCmd| {
            log.lock().unwrap().push(c);
            ok()
        };
        let t0 = Instant::now();
        t.on_present(t0, &mut send);
        assert!(log.lock().unwrap().is_empty(), "no window yet");
        *w.lock().unwrap() = World { hwnd: Some(7), alive: true, drawable: Some(0x32_0003), quieted: 0 };
        t.on_present(t0 + Duration::from_millis(20), &mut send);
        assert_eq!(*log.lock().unwrap(), [TargetCmd { mode: target_mode::WINE_X11_DRAWABLE, drawable: 0x32_0003 }]);
        assert_eq!(w.lock().unwrap().quieted, 1);
        // Later presents do nothing while the drawable stays.
        for i in 2..20 {
            t.on_present(t0 + Duration::from_millis(20 * i), &mut send);
        }
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_drawable_that_appears_late_is_waited_for_and_a_missing_one_falls_back_to_the_own_window() {
        let (mut t, w) = setup(WindowMode::Title);
        *w.lock().unwrap() = World { hwnd: Some(7), alive: true, drawable: None, quieted: 0 };
        let log = Mutex::new(Vec::new());
        let mut send = |c: TargetCmd| {
            log.lock().unwrap().push(c.mode);
            ok()
        };
        let t0 = Instant::now();
        t.on_present(t0, &mut send);
        t.on_present(t0 + Duration::from_millis(200), &mut send);
        assert!(log.lock().unwrap().is_empty(), "still waiting");
        w.lock().unwrap().drawable = Some(9);
        t.on_present(t0 + Duration::from_millis(300), &mut send);
        assert_eq!(*log.lock().unwrap(), [target_mode::WINE_X11_DRAWABLE]);

        // A driver that never answers: after the timeout the own window is asked for, once.
        let (mut t, w) = setup(WindowMode::Title);
        *w.lock().unwrap() = World { hwnd: Some(7), alive: true, drawable: None, quieted: 0 };
        let log = Mutex::new(Vec::new());
        let mut send = |c: TargetCmd| {
            log.lock().unwrap().push(c.mode);
            ok()
        };
        for i in 0..100 {
            t.on_present(t0 + Duration::from_millis(20 * i), &mut send);
        }
        assert_eq!(*log.lock().unwrap(), [target_mode::OWN_WINDOW]);
        assert!(t.finished());
    }

    #[test]
    fn a_refused_x11_target_falls_back_and_a_failed_fallback_gives_up() {
        let (mut t, w) = setup(WindowMode::Title);
        *w.lock().unwrap() = World { hwnd: Some(7), alive: true, drawable: Some(5), quieted: 0 };
        let modes = Mutex::new(Vec::new());
        let mut send = |c: TargetCmd| {
            modes.lock().unwrap().push(c.mode);
            TargetReply { status: if c.mode == target_mode::WINE_X11_DRAWABLE { 9 } else { 0 }, size: (0, 0), message: "no".into() }
        };
        t.on_present(Instant::now(), &mut send);
        assert_eq!(*modes.lock().unwrap(), [target_mode::WINE_X11_DRAWABLE, target_mode::OWN_WINDOW]);
        assert!(t.finished());
        let (mut t, w) = setup(WindowMode::Title);
        *w.lock().unwrap() = World { hwnd: Some(7), alive: true, drawable: Some(5), quieted: 0 };
        let mut send = |_: TargetCmd| TargetReply { status: 9, size: (0, 0), message: "no".into() };
        t.on_present(Instant::now(), &mut send);
        assert!(t.finished());
    }

    #[test]
    fn no_window_at_all_falls_back_after_the_find_timeout() {
        let (mut t, _w) = setup(WindowMode::Title);
        let modes = Mutex::new(Vec::new());
        let mut send = |c: TargetCmd| {
            modes.lock().unwrap().push(c.mode);
            ok()
        };
        let t0 = Instant::now();
        for i in 0..200 {
            t.on_present(t0 + Duration::from_millis(10 * i), &mut send);
        }
        assert_eq!(*modes.lock().unwrap(), [target_mode::OWN_WINDOW]);
    }

    #[test]
    fn a_window_that_goes_away_and_comes_back_gets_off_then_a_new_target() {
        let (mut t, w) = setup(WindowMode::Title);
        *w.lock().unwrap() = World { hwnd: Some(7), alive: true, drawable: Some(5), quieted: 0 };
        let log = Mutex::new(Vec::new());
        let mut send = |c: TargetCmd| {
            log.lock().unwrap().push((c.mode, c.drawable));
            ok()
        };
        let t0 = Instant::now();
        t.on_present(t0, &mut send);
        w.lock().unwrap().alive = false;
        w.lock().unwrap().hwnd = None;
        t.on_present(t0 + Duration::from_millis(50), &mut send);
        *w.lock().unwrap() = World { hwnd: Some(8), alive: true, drawable: Some(6), quieted: 0 };
        t.on_present(t0 + Duration::from_millis(200), &mut send);
        assert_eq!(*log.lock().unwrap(), [(target_mode::WINE_X11_DRAWABLE, 5), (target_mode::OFF, 0), (target_mode::WINE_X11_DRAWABLE, 6)]);
    }

    #[test]
    fn a_replaced_x11_window_is_followed() {
        let (mut t, w) = setup(WindowMode::Title);
        *w.lock().unwrap() = World { hwnd: Some(7), alive: true, drawable: Some(5), quieted: 0 };
        let log = Mutex::new(Vec::new());
        let mut send = |c: TargetCmd| {
            log.lock().unwrap().push(c.drawable);
            ok()
        };
        let t0 = Instant::now();
        t.on_present(t0, &mut send);
        w.lock().unwrap().drawable = Some(11);
        t.on_present(t0 + Duration::from_millis(50), &mut send);
        assert_eq!(*log.lock().unwrap(), [5, 11]);
    }

    #[test]
    fn the_other_modes_do_nothing() {
        for mode in [WindowMode::Own, WindowMode::Off] {
            let (mut t, w) = setup(mode);
            *w.lock().unwrap() = World { hwnd: Some(7), alive: true, drawable: Some(5), quieted: 0 };
            let mut send = |_: TargetCmd| -> TargetReply { panic!("no call expected") };
            t.on_present(Instant::now(), &mut send);
            assert!(t.finished());
        }
    }
}
