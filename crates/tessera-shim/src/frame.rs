//! Frame pacing, the CPU-only part of the console's frame events (device 0x270 to 0x288). The title
//! sets a frame interval and waits for each frame to begin. The clock starts at the first interval
//! set and ticks once per interval; the token is the frame number. Each event kind (origin, vblank,
//! flip) happens once per tick, so two waits for one kind never end on the same tick: the title polls
//! the origin with "token on time-out" (and starts its next frame at once) and is paced by a blocking
//! wait for the flip before each present.
//!
//! Ported from `victory-gpu/src/frame.rs` (set_interval, schedule, wait, statistics), with the clock
//! kept per device and time passed in so the logic is testable.
//!
//! shortcut: event offsets are ignored (every event is at the tick). A title that paces by them gets
//! the tick instead. No statistics are kept, so `GetFrameStatisticsX` returns none.
//!
//! `VICTORY_FRAME_INTERVAL_MS=<ms>` ticks at that interval whatever the title sets (0: no wait). The loader reads the same
//! variable too and patches the title's own frame-rate setting to match (`vendor/victory-loader/src/frame_rate.rs`); this file
//! only sets the clock.
//!
//! `TESSERA_FRAME_EVENTS=real|instant` (default `real`): `instant` makes every wait end at once on a tick of its own and
//! returns S_OK, so no frame event can hold the title. It is the switch that proves or clears the frame events as a brake.
//!
//! The `period` the title passes to `SetFrameIntervalX` is logged and not used: the old layer's comment says it is how many
//! intervals a frame may take to reach the display (pipeline depth), not part of the rate. Nothing in this repository says more
//! about it (docs/research/28-frame-brake.md section 2).

use std::time::Duration;

use crate::object::*;

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);
const KINDS: usize = 3;

/// `16.667` is 16,667 us; 0 is zero; negative, over a second or not a number is `None`.
pub(crate) fn parse_ms(spec: &str) -> Option<Duration> {
    let ms = spec
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|ms| ms.is_finite() && (0.0..=1000.0).contains(ms))?;
    Some(Duration::from_nanos((ms * 1e6).round() as u64))
}

fn forced_interval() -> Option<Duration> {
    parse_ms(&std::env::var("VICTORY_FRAME_INTERVAL_MS").ok()?)
}

/// `TESSERA_FRAME_EVENTS`: true for `instant`. Anything but `real` and `instant` is `real`, with a log line.
pub(crate) fn parse_instant(spec: Option<&str>) -> bool {
    match spec.map(str::trim) {
        None | Some("") | Some("real") => false,
        Some("instant") => true,
        Some(other) => {
            crate::log::shim_log!("tessera-shim: TESSERA_FRAME_EVENTS={other:?} is not real or instant; using real");
            false
        }
    }
}

struct Clock {
    start: Duration,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

/// One device's frame clock. `now` is time since any fixed origin.
pub(crate) struct Pacer {
    clock: Option<Clock>,
    /// Per event kind: the last tick a wait for it ended on.
    last: [u64; KINDS],
    frames: u64,
    forced: Option<Duration>,
    /// Every wait ends at once (`TESSERA_FRAME_EVENTS=instant`).
    instant: bool,
}

/// What a wait will do: sleep `sleep`, then end on `tick` unless it `timed_out`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub tick: u64,
    pub sleep: Duration,
    pub timed_out: bool,
}

impl Pacer {
    pub(crate) fn new(forced: Option<Duration>) -> Self {
        Self {
            clock: None,
            last: [0; KINDS],
            frames: 0,
            forced,
            instant: false,
        }
    }

    /// A pacer whose waits all end at once.
    pub(crate) fn instant(mut self) -> Self {
        self.instant = true;
        self
    }

    pub(crate) fn is_instant(&self) -> bool {
        self.instant
    }

    fn interval_for(&self, title: Duration) -> Duration {
        if self.instant { Duration::ZERO } else { self.forced.unwrap_or(title) }
    }

    fn last(&self, kind: u32) -> u64 {
        self.last[(kind as usize).min(KINDS - 1)]
    }

    /// A frame every `length_us` microseconds (0: a sixtieth of a second). Returns the interval now
    /// in force.
    pub(crate) fn set_interval(&mut self, length_us: u32, now: Duration) -> Duration {
        let title = match length_us {
            0 => SIXTIETH,
            us => Duration::from_micros(u64::from(us)),
        };
        let interval = self.interval_for(title);
        // A new interval starts from now, after the last tick handed out.
        let first = self.last.iter().copied().max().unwrap_or(0);
        self.clock = Some(Clock {
            start: now,
            interval,
            first,
        });
        interval
    }

    /// The next tick after now and after the last one a wait for `kind` ended on, and how long until
    /// it. Ticks are absolute (start plus whole intervals), so lateness never accumulates.
    pub(crate) fn next_tick(&mut self, kind: u32, now: Duration) -> (u64, Duration) {
        let initial = self.interval_for(SIXTIETH);
        let last = self.last(kind);
        let c = self.clock.get_or_insert(Clock {
            start: now,
            interval: initial,
            first: 0,
        });
        if c.interval.is_zero() {
            // No wait: every wait ends at once, on a tick of its own.
            return (last + 1, Duration::ZERO);
        }
        let elapsed = now.saturating_sub(c.start).as_nanos();
        let interval = c.interval.as_nanos().max(1);
        let tick = (c.first + (elapsed / interval + 1) as u64).max(last + 1);
        let at = u128::from(tick - c.first) * interval;
        (tick, Duration::from_nanos(at.saturating_sub(elapsed) as u64))
    }

    /// Decides a wait. A blocking wait for an event that has happened since the last wait for it
    /// ended (a frame took longer than a tick) ends at once, on the tick that passed.
    pub(crate) fn plan_wait(&mut self, kind: u32, timeout_ms: u32, now: Duration) -> Plan {
        let (mut tick, mut wait) = self.next_tick(kind, now);
        let limit = Duration::from_millis(u64::from(timeout_ms));
        if limit >= wait && tick > self.last(kind) + 1 {
            tick -= 1;
            wait = Duration::ZERO;
        }
        if wait > limit {
            Plan {
                tick,
                sleep: limit,
                timed_out: true,
            }
        } else {
            Plan {
                tick,
                sleep: wait,
                timed_out: false,
            }
        }
    }

    /// Ends a wait after its sleep. Returns the result and, for a frame begun, the new token.
    pub(crate) fn finish(&mut self, kind: u32, flags: u32, plan: Plan) -> (HRESULT, Option<u64>) {
        let slot = (kind as usize).min(KINDS - 1);
        let hr = if plan.timed_out {
            TIMEOUT
        } else {
            self.last[slot] = self.last[slot].max(plan.tick);
            S_OK
        };
        // A frame begun on a time-out takes no tick: its flip still does.
        let token = (kind == ORIGIN && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0)).then(|| {
            self.frames += 1;
            self.frames
        });
        (hr, token)
    }

    /// Frames begun so far.
    #[cfg(test)]
    pub(crate) fn frames(&self) -> u64 {
        self.frames
    }
}

pub(crate) fn new_pacer() -> Pacer {
    let pacer = Pacer::new(forced_interval());
    if parse_instant(std::env::var("TESSERA_FRAME_EVENTS").ok().as_deref()) { pacer.instant() } else { pacer }
}

fn pacer<'a>(this: This) -> std::sync::MutexGuard<'a, Pacer> {
    crate::device::pacer(this).lock()
}

fn now(this: This) -> Duration {
    Duration::from_nanos(crate::device::context(this).timestamp())
}

/// Device 0x270 `(output, length in microseconds, period, flags)`.
pub(crate) extern "system" fn set_interval(
    this: This,
    _output: This,
    length: u32,
    period: u32,
    _flags: u32,
) -> HRESULT {
    crate::diag::note(DEVICE, 0x270 / 8);
    let (interval, instant) = {
        let mut p = pacer(this);
        (p.set_interval(length, now(this)), p.is_instant())
    };
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let us = interval.as_micros() as u64;
    // A change of the period alone is a line too: the title may change it without changing the interval.
    let key = us << 16 | u64::from(period & 0xffff);
    if LAST.swap(key, std::sync::atomic::Ordering::Relaxed) != key {
        crate::log::shim_log!(
            "tessera-shim: frame interval {us} us (title asked {length} us, period {period}; period is logged, not used: {period} x {length} us would be {} us; frame events {}{})",
            u64::from(period) * u64::from(length),
            if instant { "instant (TESSERA_FRAME_EVENTS=instant)" } else { "real" },
            if forced_interval().is_some() { ", clock forced by VICTORY_FRAME_INTERVAL_MS" } else { "" }
        );
    }
    S_OK
}

/// Device 0x278: events happen at every tick, so scheduling is nothing.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::FrameSchedule);
    crate::diag::note(DEVICE, 0x278 / 8);
    S_OK
}

/// Device 0x280 `(kind, timeout in ms, list, flags, token out)`: blocks until the next tick or the
/// time-out; an origin wait then hands out the new frame's token.
pub(crate) extern "system" fn wait(
    this: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::FrameWait).kind(kind);
    crate::diag::note(DEVICE, 0x280 / 8);
    let plan = pacer(this).plan_wait(kind, timeout_ms, now(this));
    if !plan.sleep.is_zero() {
        std::thread::sleep(plan.sleep);
    }
    let (hr, new) = pacer(this).finish(kind, flags, plan);
    if let Some(frame) = new {
        write(token, frame);
    }
    hr
}

/// Device 0x288 `(token, kinds, count out, out)`: no statistics are kept.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    crate::diag::note(DEVICE, 0x288 / 8);
    write(count, 0);
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn the_switch_reads_milliseconds() {
        assert_eq!(parse_ms("16.667"), Some(Duration::from_micros(16_667)));
        assert_eq!(parse_ms(" 8.333 "), Some(Duration::from_micros(8_333)));
        assert_eq!(parse_ms("0"), Some(Duration::ZERO));
        assert_eq!(parse_ms("-1"), None);
        assert_eq!(parse_ms("1001"), None);
        assert_eq!(parse_ms("NaN"), None);
        assert_eq!(parse_ms("fast"), None);
    }

    #[test]
    fn a_zero_length_means_a_sixtieth_and_the_switch_wins() {
        let mut p = Pacer::new(None);
        assert_eq!(p.set_interval(0, MS(0)), SIXTIETH);
        assert_eq!(p.set_interval(33_333, MS(0)), Duration::from_micros(33_333));
        let mut forced = Pacer::new(Some(MS(5)));
        assert_eq!(forced.set_interval(33_333, MS(0)), MS(5));
    }

    #[test]
    fn ticks_are_whole_intervals_from_the_start() {
        let mut p = Pacer::new(None);
        p.set_interval(10_000, MS(100));
        // 3 ms into the first interval: tick 1 in 7 ms.
        assert_eq!(p.next_tick(0, MS(103)), (1, MS(7)));
        // Late by 25 ms: still absolute, tick 3 at 30 ms.
        assert_eq!(p.next_tick(0, MS(125)), (3, MS(5)));
    }

    #[test]
    fn origin_waits_hand_out_consecutive_tokens() {
        let mut p = Pacer::new(None);
        p.set_interval(10_000, MS(0));
        let a = p.plan_wait(ORIGIN, 1000, MS(1));
        assert_eq!((a.tick, a.sleep, a.timed_out), (1, MS(9), false));
        assert_eq!(p.finish(ORIGIN, 0, a), (S_OK, Some(1)));
        let b = p.plan_wait(ORIGIN, 1000, MS(10));
        assert_eq!(b.tick, 2);
        assert_eq!(p.finish(ORIGIN, 0, b), (S_OK, Some(2)));
        assert_eq!(p.frames(), 2);
    }

    #[test]
    fn a_poll_times_out_and_only_gets_a_token_when_asked() {
        let mut p = Pacer::new(None);
        p.set_interval(10_000, MS(0));
        let poll = p.plan_wait(ORIGIN, 0, MS(1));
        assert!(poll.timed_out && poll.sleep.is_zero());
        assert_eq!(p.finish(ORIGIN, 0, poll), (TIMEOUT, None));
        let poll = p.plan_wait(ORIGIN, 0, MS(1));
        assert_eq!(p.finish(ORIGIN, TOKEN_ON_TIMEOUT, poll), (TIMEOUT, Some(1)));
        // A time-out takes no tick.
        assert_eq!(p.last(ORIGIN), 0);
    }

    #[test]
    fn a_late_blocking_wait_ends_at_once_on_the_tick_that_passed() {
        let mut p = Pacer::new(None);
        p.set_interval(10_000, MS(0));
        let first = p.plan_wait(2, 1000, MS(1));
        p.finish(2, 0, first);
        // The frame took 35 ms: ticks 2 and 3 passed unclaimed.
        let late = p.plan_wait(2, 1000, MS(35));
        assert_eq!((late.tick, late.sleep, late.timed_out), (3, Duration::ZERO, false));
        p.finish(2, 0, late);
        // The next flip is the next tick, not the same one.
        let next = p.plan_wait(2, 1000, MS(35));
        assert_eq!(next.tick, 4);
    }

    #[test]
    fn flips_of_a_60_ms_interval_take_a_tick_each() {
        let mut p = Pacer::new(None);
        p.set_interval(60_000, MS(0));
        let mut ticks = Vec::new();
        let mut t = MS(0);
        for _ in 0..4 {
            let origin = p.plan_wait(ORIGIN, 0, t);
            p.finish(ORIGIN, TOKEN_ON_TIMEOUT, origin);
            let flip = p.plan_wait(2, u32::MAX, t);
            t += flip.sleep;
            p.finish(2, 0, flip);
            ticks.push(flip.tick);
        }
        assert_eq!(ticks, [1, 2, 3, 4]);
        assert_eq!(p.frames(), 4);
    }

    #[test]
    fn a_zero_interval_never_waits() {
        let mut p = Pacer::new(Some(Duration::ZERO));
        let a = p.plan_wait(0, 1000, MS(5));
        assert_eq!((a.tick, a.sleep), (1, Duration::ZERO));
        p.finish(0, 0, a);
        assert_eq!(p.plan_wait(0, 1000, MS(5)).tick, 2);
    }

    #[test]
    fn a_new_interval_goes_on_from_the_last_tick() {
        let mut p = Pacer::new(None);
        p.set_interval(10_000, MS(0));
        let a = p.plan_wait(2, 1000, MS(1));
        p.finish(2, 0, a);
        p.set_interval(20_000, MS(100));
        assert_eq!(p.next_tick(0, MS(105)).0, 2);
    }

    #[test]
    fn instant_events_never_sleep_whatever_the_title_or_the_switch_asks() {
        assert!(!parse_instant(None));
        assert!(!parse_instant(Some("real")));
        assert!(parse_instant(Some(" instant ")));
        assert!(!parse_instant(Some("quick")), "an unknown value is real");
        let mut p = Pacer::new(Some(MS(50))).instant();
        assert_eq!(p.set_interval(33_333, MS(0)), Duration::ZERO);
        for kind in [0, 1, 2] {
            let plan = p.plan_wait(kind, 1000, MS(1));
            assert_eq!((plan.sleep, plan.timed_out), (Duration::ZERO, false));
            assert_eq!(p.finish(kind, 0, plan).0, S_OK);
        }
        // Before any interval was set too.
        let mut fresh = Pacer::new(None).instant();
        assert_eq!(fresh.plan_wait(2, u32::MAX, MS(5)).sleep, Duration::ZERO);
        // Three flips in a row, each on a tick of its own, as the zero interval does.
        let ticks: Vec<u64> = (0..3)
            .map(|_| {
                let plan = fresh.plan_wait(2, 1000, MS(5));
                fresh.finish(2, 0, plan);
                plan.tick
            })
            .collect();
        assert_eq!(ticks, [1, 2, 3]);
    }

    /// The arithmetic behind "period 3": the title's 33,333 us interval times its period 3 is 99,999 us, the 10 frames a second of
    /// the world; a flip wait lasts one interval, whatever the period, and three waits of one kind in a frame last three.
    #[test]
    fn a_wait_lasts_one_interval_and_k_waits_of_one_kind_in_a_frame_last_k_intervals() {
        let mut p = Pacer::new(None);
        p.set_interval(33_333, MS(0));
        let mut t = MS(0);
        for _ in 0..3 {
            let plan = p.plan_wait(2, u32::MAX, t);
            assert!(plan.sleep <= Duration::from_micros(33_333));
            t += plan.sleep;
            p.finish(2, 0, plan);
        }
        assert_eq!(t, Duration::from_micros(99_999));
        assert_eq!(3 * 33_333, 99_999);
    }

    #[test]
    fn waits_before_any_interval_use_a_sixtieth() {
        let mut p = Pacer::new(None);
        let a = p.plan_wait(0, 1000, MS(0));
        assert_eq!((a.tick, a.sleep), (1, SIXTIETH));
    }
}
