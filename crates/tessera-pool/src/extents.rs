//! Reservation extents: what the title reserved, committed and showed pool pages in, recorded by the
//! side that owns the pool.
//!
//! `VirtualFree(address, 0, MEM_RELEASE)` names no size: the system knows the extent from the
//! reservation. A pool that must forget its mappings when the title releases a reservation has to know
//! the extent too, so it records every reservation here ([`Extents::reserve`]). The module holds no
//! Vulkan or system state; it answers which ranges the caller must hand to [`crate::Pool::unmap`] with
//! [`crate::Restore::Forget`] after Wine has taken the memory back, or before, since `Forget` touches no
//! address space.
//!
//! The states follow what the vendored HLE does (`vendor/victory-hle/src/modules/xmem.rs`): a
//! reservation of 64 KiB pages is a placeholder; `split` cuts a placeholder in two; a view of physical
//! pages replaces a placeholder (`show`); unmapping returns the view to a placeholder (`unmap`); plain
//! reservations are committed and decommitted in parts.

use std::collections::BTreeMap;

/// What a stretch of a reservation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Reserved address space, no access (a plain `MEM_RESERVE`).
    Reserved,
    /// Committed private memory.
    Committed,
    /// A placeholder: address space that a view of physical pages can replace.
    Placeholder,
    /// A view of pool pages replaced the placeholder here.
    View,
}

/// Why a call was refused. Nothing changes when one is returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtentError {
    /// The range overlaps a reservation that exists.
    Overlaps,
    /// The range is not inside one reservation.
    NotReserved,
    /// A release named a size other than 0 (the system refuses it), or an address that is not the base
    /// of a reservation.
    BadRelease,
    /// A view was asked over memory that is not a placeholder, or a split of something that is not.
    NotPlaceholder,
}

#[derive(Clone, Debug)]
struct Reservation {
    len: u64,
    /// Stretches in address order, from the base, covering `len` exactly. Neighbours differ in state.
    pieces: Vec<(u64, State)>,
}

impl Reservation {
    fn set(&mut self, off: u64, len: u64, state: State) {
        let end = off + len;
        let mut out: Vec<(u64, State)> = Vec::with_capacity(self.pieces.len() + 2);
        let mut at = 0;
        for &(plen, pstate) in &self.pieces {
            let (s, e) = (at, at + plen);
            at = e;
            if e <= off || s >= end {
                out.push((plen, pstate));
                continue;
            }
            if s < off {
                out.push((off - s, pstate));
            }
            if s <= off {
                out.push((len, state));
            }
            if e > end {
                out.push((e - end, pstate));
            }
        }
        // Merge neighbours of one state.
        let mut merged: Vec<(u64, State)> = Vec::with_capacity(out.len());
        for (l, st) in out {
            match merged.last_mut() {
                Some((pl, ps)) if *ps == st => *pl += l,
                _ => merged.push((l, st)),
            }
        }
        self.pieces = merged;
    }

    /// The stretches inside `[off, off + len)` that are in `state`, as (offset, length).
    fn ranges_in(&self, off: u64, len: u64, state: State) -> Vec<(u64, u64)> {
        let end = off + len;
        let mut at = 0;
        let mut v = Vec::new();
        for &(plen, pstate) in &self.pieces {
            let (s, e) = (at, at + plen);
            at = e;
            if pstate == state && e > off && s < end {
                let (a, b) = (s.max(off), e.min(end));
                v.push((a, b - a));
            }
        }
        v
    }

    fn all(&self, off: u64, len: u64, state: State) -> bool {
        self.ranges_in(off, len, state).iter().map(|r| r.1).sum::<u64>() == len
    }
}

/// The reservations of the title's address space.
#[derive(Clone, Debug, Default)]
pub struct Extents {
    map: BTreeMap<u64, Reservation>,
}

impl Extents {
    /// An empty record.
    pub fn new() -> Extents {
        Extents::default()
    }

    /// How many reservations exist.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// True when nothing is reserved.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn find(&self, base: u64, len: u64) -> Option<(u64, &Reservation)> {
        let (&b, r) = self.map.range(..=base).next_back()?;
        (base.checked_add(len)? <= b + r.len).then_some((b, r))
    }

    fn find_mut(&mut self, base: u64, len: u64) -> Option<(u64, &mut Reservation)> {
        let (&b, r) = self.map.range_mut(..=base).next_back()?;
        (base.checked_add(len)? <= b + r.len).then_some((b, r))
    }

    /// Records a reservation `[base, base + len)` as `state` (`Reserved` for a plain `MEM_RESERVE`,
    /// `Placeholder` for one that views will replace, `Committed` for reserve and commit in one call).
    pub fn reserve(&mut self, base: u64, len: u64, state: State) -> Result<(), ExtentError> {
        let end = base.checked_add(len).filter(|_| len > 0).ok_or(ExtentError::Overlaps)?;
        let before = self.map.range(..end).next_back().is_some_and(|(&b, r)| b + r.len > base);
        if before {
            return Err(ExtentError::Overlaps);
        }
        self.map.insert(base, Reservation { len, pieces: vec![(len, state)] });
        Ok(())
    }

    /// The extent of the reservation that starts at `base`, if there is one.
    pub fn extent_of(&self, base: u64) -> Option<u64> {
        self.map.get(&base).map(|r| r.len)
    }

    /// The state of the byte at `address`, if it is reserved.
    pub fn state_at(&self, address: u64) -> Option<State> {
        let (b, r) = self.find(address, 1)?;
        let mut at = b;
        for &(l, s) in &r.pieces {
            if address < at + l {
                return Some(s);
            }
            at += l;
        }
        None
    }

    /// `VirtualFree(base, size, MEM_RELEASE)`. The system accepts only size 0 and the base of a
    /// reservation; the whole recorded extent goes. Returns the ranges that showed pool pages: the caller
    /// forgets them in the pool. (The HLE's own `VirtualFree` override gets exactly this call.)
    pub fn release(&mut self, base: u64, size: u64) -> Result<Vec<(u64, u64)>, ExtentError> {
        if size != 0 {
            return Err(ExtentError::BadRelease);
        }
        let r = self.map.remove(&base).ok_or(ExtentError::BadRelease)?;
        Ok(r.ranges_in(0, r.len, State::View).into_iter().map(|(o, l)| (base + o, l)).collect())
    }

    /// Commits `[base, base + len)` of a reservation. Parts that show pool pages stay as they are (the
    /// system leaves a view alone under a commit); the rest becomes committed.
    pub fn commit(&mut self, base: u64, len: u64) -> Result<(), ExtentError> {
        let (b, r) = self.find_mut(base, len).ok_or(ExtentError::NotReserved)?;
        let views = r.ranges_in(base - b, len, State::View);
        r.set(base - b, len, State::Committed);
        for (o, l) in views {
            r.set(o, l, State::View);
        }
        Ok(())
    }

    /// Decommits `[base, base + len)`. Wine puts empty memory over the range, so every stretch that
    /// showed pool pages is returned: the pool must forget it. The range becomes `Reserved`.
    pub fn decommit(&mut self, base: u64, len: u64) -> Result<Vec<(u64, u64)>, ExtentError> {
        let (b, r) = self.find_mut(base, len).ok_or(ExtentError::NotReserved)?;
        let views = r.ranges_in(base - b, len, State::View);
        r.set(base - b, len, State::Reserved);
        Ok(views.into_iter().map(|(o, l)| (b + o, l)).collect())
    }

    /// `VirtualFree(base, len, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER)`: cuts `[base, base + len)` out of
    /// a placeholder. The pieces stay placeholders; only the boundary is new (recorded by the merge
    /// rule as nothing, because the state does not change). Refused when any of the range is not a
    /// placeholder (a view or committed memory).
    pub fn split(&mut self, base: u64, len: u64) -> Result<(), ExtentError> {
        let (b, r) = self.find(base, len).ok_or(ExtentError::NotReserved)?;
        if !r.all(base - b, len, State::Placeholder) {
            return Err(ExtentError::NotPlaceholder);
        }
        Ok(())
    }

    /// `MapViewOfFile3(..., MEM_REPLACE_PLACEHOLDER)`: a view of pool pages replaces the placeholder at
    /// `[base, base + len)`.
    pub fn show(&mut self, base: u64, len: u64) -> Result<(), ExtentError> {
        let (b, r) = self.find_mut(base, len).ok_or(ExtentError::NotReserved)?;
        if !r.all(base - b, len, State::Placeholder) {
            return Err(ExtentError::NotPlaceholder);
        }
        r.set(base - b, len, State::View);
        Ok(())
    }

    /// `UnmapViewOfFile2(..., MEM_PRESERVE_PLACEHOLDER)`: the view at `[base, base + len)` becomes a
    /// placeholder again. Returns the stretches that were views (the pool forgets them).
    pub fn unshow(&mut self, base: u64, len: u64) -> Result<Vec<(u64, u64)>, ExtentError> {
        let (b, r) = self.find_mut(base, len).ok_or(ExtentError::NotReserved)?;
        let views = r.ranges_in(base - b, len, State::View);
        for &(o, l) in &views {
            r.set(o, l, State::Placeholder);
        }
        Ok(views.into_iter().map(|(o, l)| (b + o, l)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u64 = 0x1_0000_0000;
    const M: u64 = 1 << 20;

    #[test]
    fn reserve_only_records_the_extent_and_refuses_overlap() {
        let mut e = Extents::new();
        e.reserve(A, 16 * M, State::Reserved).unwrap();
        assert_eq!(e.extent_of(A), Some(16 * M));
        assert_eq!(e.state_at(A + 5 * M), Some(State::Reserved));
        assert_eq!(e.state_at(A + 16 * M), None);
        assert_eq!(e.reserve(A + 8 * M, M, State::Reserved), Err(ExtentError::Overlaps));
        assert_eq!(e.reserve(A - M, 2 * M, State::Reserved), Err(ExtentError::Overlaps));
        e.reserve(A + 16 * M, M, State::Reserved).unwrap();
        assert_eq!(e.len(), 2);
    }

    #[test]
    fn release_with_size_zero_uses_the_recorded_extent() {
        let mut e = Extents::new();
        e.reserve(A, 16 * M, State::Placeholder).unwrap();
        e.show(A + 2 * M, 2 * M).unwrap();
        e.show(A + 8 * M, M).unwrap();
        // The system refuses a size and an address inside the reservation.
        assert_eq!(e.release(A, M), Err(ExtentError::BadRelease));
        assert_eq!(e.release(A + M, 0), Err(ExtentError::BadRelease));
        let mut gone = e.release(A, 0).unwrap();
        gone.sort();
        assert_eq!(gone, vec![(A + 2 * M, 2 * M), (A + 8 * M, M)]);
        assert!(e.is_empty());
        assert_eq!(e.release(A, 0), Err(ExtentError::BadRelease), "released once");
        // The address range can be reserved again.
        e.reserve(A + 4 * M, M, State::Reserved).unwrap();
    }

    #[test]
    fn commit_and_decommit_work_in_parts_and_report_the_views_they_destroy() {
        let mut e = Extents::new();
        e.reserve(A, 8 * M, State::Reserved).unwrap();
        e.commit(A, 4 * M).unwrap();
        assert_eq!(e.state_at(A + 3 * M), Some(State::Committed));
        assert_eq!(e.state_at(A + 4 * M), Some(State::Reserved));
        assert_eq!(e.commit(A + 7 * M, 2 * M), Err(ExtentError::NotReserved), "reaches past the reservation");
        // Decommit of committed memory with no view reports nothing.
        assert!(e.decommit(A + M, M).unwrap().is_empty());
        assert_eq!(e.state_at(A + M), Some(State::Reserved));
        assert_eq!(e.state_at(A + 2 * M), Some(State::Committed));
    }

    #[test]
    fn placeholder_split_show_unshow_as_the_hle_does_it() {
        let mut e = Extents::new();
        // One reservation of 64 KiB pages, a placeholder.
        e.reserve(A, 8 * M, State::Placeholder).unwrap();
        // `show` splits first (`split`), then replaces; a split of a view is refused.
        e.split(A + M, M).unwrap();
        e.show(A + M, M).unwrap();
        assert_eq!(e.state_at(A + M), Some(State::View));
        assert_eq!(e.state_at(A), Some(State::Placeholder));
        assert_eq!(e.split(A + M, M / 2), Err(ExtentError::NotPlaceholder));
        assert_eq!(e.show(A + M / 2, M), Err(ExtentError::NotPlaceholder), "half view, half placeholder");
        // A view over a view is replaced by unshowing first (`unmap` then `map`).
        assert_eq!(e.unshow(A + M, M).unwrap(), vec![(A + M, M)]);
        e.show(A + M, M / 2).unwrap();
        e.show(A + M + M / 2, M / 2).unwrap();
        // Unshowing a range that holds two views and a hole reports the two.
        let mut got = e.unshow(A, 4 * M).unwrap();
        got.sort();
        assert_eq!(got, vec![(A + M, M)], "adjacent views are reported as one stretch");
        assert_eq!(e.state_at(A + M), Some(State::Placeholder));
    }

    #[test]
    fn decommit_reports_views_that_wine_would_destroy() {
        let mut e = Extents::new();
        e.reserve(A, 8 * M, State::Placeholder).unwrap();
        e.show(A, 2 * M).unwrap();
        e.show(A + 4 * M, M).unwrap();
        let mut got = e.decommit(A + M, 4 * M).unwrap();
        got.sort();
        assert_eq!(got, vec![(A + M, M), (A + 4 * M, M)]);
        assert_eq!(e.state_at(A), Some(State::View), "the first megabyte is outside the range");
        assert_eq!(e.state_at(A + M), Some(State::Reserved));
    }

    #[test]
    fn commit_leaves_views_alone() {
        let mut e = Extents::new();
        e.reserve(A, 4 * M, State::Placeholder).unwrap();
        e.show(A + M, M).unwrap();
        e.commit(A, 4 * M).unwrap();
        assert_eq!(e.state_at(A + M), Some(State::View));
        assert_eq!(e.state_at(A), Some(State::Committed));
        assert_eq!(e.state_at(A + 2 * M), Some(State::Committed));
    }
}
