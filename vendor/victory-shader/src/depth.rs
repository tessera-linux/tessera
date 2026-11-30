//! A stack floor for the translator's recursive analyses.
//!
//! Several analyses walk the program by recursion: the lane-mask diagrams and
//! the masks behind them ([`crate::structure`]), address sums, copy chains
//! and spilled lanes ([`crate::resource`]), lane booleans and per-lane
//! descriptors in lowering. Their depth follows the program (the length of a
//! chain of definitions, the number of atoms in a mask). A large enough
//! program overflows the stack of a pipeline worker, and a stack overflow
//! ends the whole process; it cannot be caught where it happens.
//!
//! [`crate::emit::translate`] therefore runs inside [`guarded`], which notes
//! the lowest stack address the walks may reach. Each recursive walk asks
//! [`too_deep`] before it descends. Below the floor it returns a stand-in at
//! once, every later check answers the same, the whole analysis unwinds, and
//! the translation is refused with [`crate::ShaderError::TooDeep`]. That
//! error is a different value from `Unsupported`, so a cache of refusals can
//! tell a program the translator cannot do from one that ran out of stack
//! on this thread (a bigger stack may translate it).
//!
//! Outside [`guarded`] (tests, tools that call the analyses directly) nothing
//! is checked.
//!
//! Source: the idea and the shape of this guard follow Whiplash's
//! `victory-shader/src/depth.rs` (GPL-3.0), written again here for this
//! vendored copy. See `vendor/README.md`.

use std::cell::Cell;

/// The refusal text of a program whose analysis reached the floor.
pub const TOO_DEEP: &str = "a program whose analysis recursed past the stack guard";

/// Stack kept below the floor: room for the frames between two checks, for
/// the unwinding after the first trip, and for the guard page. On a thread
/// with a small stack the floor keeps a quarter of it instead.
pub const HEADROOM: usize = 1 << 20;

/// Where the thread's stack limits are not asked for (not Windows): how far
/// below [`guarded`]'s own frame the walks may go. It fits inside the 2 MiB
/// of a spawned thread's default stack.
#[cfg(not(windows))]
const BUDGET: usize = 1536 << 10;

thread_local! {
    /// The lowest stack address the walks may reach (0: not guarded).
    static FLOOR: Cell<usize> = const { Cell::new(0) };
    /// A walk reached [`FLOOR`] during this guarded run.
    static TRIPPED: Cell<bool> = const { Cell::new(false) };
}

/// An address in the caller's frame. The stack grows down on every host the
/// translator runs on.
#[inline(always)]
fn here() -> usize {
    let marker = 0u8;
    std::hint::black_box(&marker) as *const u8 as usize
}

#[cfg(windows)]
fn default_floor() -> usize {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: the call writes this thread's two stack limits into the two locals.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    if low == 0 || high <= low {
        return here().saturating_sub(1536 << 10);
    }
    low.saturating_add(HEADROOM.min((high - low) / 4))
}

#[cfg(not(windows))]
fn default_floor() -> usize {
    here().saturating_sub(BUDGET)
}

/// Runs `f` with the walks bounded, and says whether one reached the floor.
/// A nested call shares the outermost call's floor and outcome.
pub fn guarded<R>(f: impl FnOnce() -> R) -> (R, bool) {
    guarded_at(default_floor, f)
}

/// [`guarded`] with the floor chosen by `floor` (called only when this is the
/// outermost guard).
fn guarded_at<R>(floor: impl FnOnce() -> usize, f: impl FnOnce() -> R) -> (R, bool) {
    if FLOOR.get() != 0 {
        let r = f();
        return (r, TRIPPED.get());
    }
    // Cleared on the way out, by a panic too.
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FLOOR.set(0);
            TRIPPED.set(false);
        }
    }
    FLOOR.set(floor());
    TRIPPED.set(false);
    let _reset = Reset;
    let r = f();
    (r, TRIPPED.get())
}

/// [`guarded`] with a floor `bytes` below the caller's frame, so a test can
/// reach it with a short recursion. `bytes` below 1 count as 1.
#[cfg(test)]
pub(crate) fn guarded_within<R>(bytes: usize, f: impl FnOnce() -> R) -> (R, bool) {
    guarded_at(|| here().saturating_sub(bytes.max(1)), f)
}

/// Whether a recursive walk must stop here: the stack is at the floor, or a
/// walk already reached it during this guarded run. The caller returns a
/// stand-in without recursing and leaves it out of any memo; the translation
/// is refused afterwards.
#[inline]
pub fn too_deep() -> bool {
    let floor = FLOOR.get();
    if floor == 0 {
        return false;
    }
    if TRIPPED.get() {
        return true;
    }
    if here() < floor {
        TRIPPED.set(true);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShaderError;

    /// Recursion that only the floor stops. Each level keeps a frame alive
    /// across the call, so the compiler cannot turn it into a loop.
    fn down(n: u64) -> u64 {
        if too_deep() {
            return 0;
        }
        let pad = [n; 64];
        let deeper = down(n + 1);
        std::hint::black_box(&pad);
        1 + deeper
    }

    #[test]
    fn unbounded_recursion_stops_at_the_floor() {
        // A thread whose stack is bigger than the floor's distance, so that
        // the floor and not the end of the stack ends the recursion.
        let (levels, tripped) = std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(|| guarded(|| down(0)))
            .unwrap()
            .join()
            .unwrap();
        assert!(tripped, "the floor was reached");
        assert!(levels > 100);
        assert!(!too_deep(), "nothing is checked outside `guarded`");
    }

    #[test]
    fn a_low_floor_refuses_a_short_recursion() {
        let (levels, tripped) = guarded_within(64 << 10, || down(0));
        assert!(tripped);
        assert!(levels >= 1, "some levels ran before the floor");
        assert_eq!(FLOOR.get(), 0, "the floor is cleared afterwards");
        assert!(!TRIPPED.get());
    }

    #[test]
    fn shallow_work_is_not_refused() {
        assert_eq!(guarded(|| 1 + 1), (2, false));
        assert_eq!(guarded_within(1 << 20, || 1 + 1), (2, false));
        assert_eq!(FLOOR.get(), 0);
    }

    #[test]
    fn a_nested_guard_shares_the_outer_outcome() {
        let ((inner, outer_flag), tripped) = guarded_within(64 << 10, || {
            let inner = guarded(|| down(0));
            (inner, too_deep())
        });
        assert!(inner.1 && outer_flag && tripped);
    }

    #[test]
    fn a_panic_clears_the_floor() {
        let r = std::panic::catch_unwind(|| guarded_within(64 << 10, || panic!("inside")));
        assert!(r.is_err());
        assert_eq!(FLOOR.get(), 0);
        assert!(!too_deep());
    }

    #[test]
    fn too_deep_error_is_distinct_from_unsupported() {
        assert!(ShaderError::TooDeep.is_too_deep());
        assert_eq!(ShaderError::TooDeep.to_string(), TOO_DEEP);
        assert!(!ShaderError::Unsupported { offset: 0, what: TOO_DEEP }.is_too_deep());
        assert!(!ShaderError::NotDxbc.is_too_deep());
    }
}
