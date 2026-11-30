//! The free list of one page class: runs of free pages that may cross chunk boundaries.
//!
//! A run of consecutive page numbers is contiguous in the title's address space whatever chunk each page
//! lives in, because every user of a page works out its chunk per page (`page / chunk_pages`). So the list
//! merges runs across chunk boundaries. [`FreeList::find`] with `in_chunk` set keeps the old rule (the run
//! lies inside one chunk) for a caller that needs one buffer under the whole run.
//!
//! The list holds no Vulkan state, so the tests here need no device.

use std::collections::BTreeMap;

/// Free runs of one class: first page to length. Neighbouring runs are always merged, also across chunks.
#[derive(Debug, Clone)]
pub(crate) struct FreeList {
    chunk_pages: u32,
    runs: BTreeMap<u32, u32>,
}

impl FreeList {
    /// A list with every page of `pages` free; chunks hold `chunk_pages` pages each.
    pub(crate) fn full(pages: u32, chunk_pages: u32) -> FreeList {
        let mut runs = BTreeMap::new();
        if pages > 0 {
            runs.insert(0, pages);
        }
        FreeList { chunk_pages: chunk_pages.max(1), runs }
    }

    /// A list with no free page (test states).
    #[cfg(test)]
    pub(crate) fn empty(chunk_pages: u32) -> FreeList {
        FreeList { chunk_pages: chunk_pages.max(1), runs: BTreeMap::new() }
    }

    /// The free runs, lowest first.
    #[cfg(test)]
    pub(crate) fn runs(&self) -> Vec<(u32, u32)> {
        self.runs.iter().map(|(&f, &l)| (f, l)).collect()
    }

    /// The first page of the lowest free run of `count` pages. With `in_chunk` the run must lie inside one
    /// chunk. On failure: the longest run that could have been used.
    pub(crate) fn find(&self, count: u32, in_chunk: bool) -> Result<u32, u32> {
        let cp = self.chunk_pages as u64;
        for (&first, &len) in &self.runs {
            if !in_chunk {
                if len >= count {
                    return Ok(first);
                }
                continue;
            }
            let end = first as u64 + len as u64;
            let mut s = first as u64;
            while s + count as u64 <= end {
                let chunk_end = (s / cp + 1) * cp;
                if s + count as u64 <= chunk_end {
                    return Ok(s as u32);
                }
                s = chunk_end;
            }
        }
        Err(self.largest(in_chunk))
    }

    /// The longest free run; with `in_chunk` the longest piece of a run inside one chunk.
    pub(crate) fn largest(&self, in_chunk: bool) -> u32 {
        let cp = self.chunk_pages as u64;
        let mut best = 0u64;
        for (&first, &len) in &self.runs {
            if !in_chunk {
                best = best.max(len as u64);
                continue;
            }
            let end = first as u64 + len as u64;
            let mut s = first as u64;
            while s < end {
                let chunk_end = ((s / cp + 1) * cp).min(end);
                best = best.max(chunk_end - s);
                s = chunk_end;
            }
        }
        best as u32
    }

    /// Takes `[first, first + count)` out of the free run that holds it. The range must be free (from `find`).
    pub(crate) fn take(&mut self, first: u32, count: u32) {
        let (&rf, &rl) = self.runs.range(..=first).next_back().expect("the range lies in a free run");
        assert!(first + count <= rf + rl, "the range lies in one free run");
        self.runs.remove(&rf);
        if first > rf {
            self.runs.insert(rf, first - rf);
        }
        if first + count < rf + rl {
            self.runs.insert(first + count, rf + rl - first - count);
        }
    }

    /// Returns `[first, first + count)` and merges it with the runs before and after, across chunks.
    pub(crate) fn give(&mut self, first: u32, count: u32) {
        let (mut start, mut len) = (first, count);
        if let Some((&pf, &pl)) = self.runs.range(..first).next_back()
            && pf + pl == first
        {
            self.runs.remove(&pf);
            start = pf;
            len += pl;
        }
        if let Some(&nl) = self.runs.get(&(first + count)) {
            self.runs.remove(&(first + count));
            len += nl;
        }
        self.runs.insert(start, len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spanning_run_crosses_a_boundary() {
        let mut f = FreeList::full(40, 16);
        assert_eq!(f.runs(), vec![(0, 40)]);
        assert_eq!(f.find(10, true), Ok(0));
        f.take(0, 10);
        // 14 pages do not fit in the rest of chunk 0 (6) but fit across the boundary.
        assert_eq!(f.find(14, true), Ok(16));
        assert_eq!(f.find(14, false), Ok(10));
        f.take(10, 14);
        assert_eq!(f.runs(), vec![(24, 16)]);
    }

    #[test]
    fn a_run_longer_than_a_chunk() {
        let f = FreeList::full(40, 16);
        assert_eq!(f.find(17, true), Err(16));
        assert_eq!(f.find(17, false), Ok(0));
        assert_eq!(f.find(41, false), Err(40));
    }

    #[test]
    fn in_chunk_skips_to_the_next_chunk() {
        let mut f = FreeList::full(48, 16);
        f.take(0, 12);
        // Free: 12..48. Four pages are left in chunk 0; eight do not fit there.
        assert_eq!(f.find(4, true), Ok(12));
        assert_eq!(f.find(8, true), Ok(16));
        assert_eq!(f.largest(true), 16);
        assert_eq!(f.largest(false), 36);
    }

    #[test]
    fn give_merges_across_chunk_boundaries() {
        let mut f = FreeList::full(48, 16);
        f.take(0, 48);
        assert_eq!(f.runs(), vec![]);
        f.give(0, 16);
        f.give(32, 16);
        assert_eq!(f.runs(), vec![(0, 16), (32, 16)]);
        f.give(16, 16);
        assert_eq!(f.runs(), vec![(0, 48)], "the three chunks are one run again");
        assert_eq!(f.find(48, false), Ok(0));
    }

    #[test]
    fn take_from_the_middle_splits() {
        let mut f = FreeList::full(32, 16);
        f.take(14, 4);
        assert_eq!(f.runs(), vec![(0, 14), (18, 14)]);
        f.give(14, 4);
        assert_eq!(f.runs(), vec![(0, 32)]);
    }

    #[test]
    fn last_chunk_may_be_short() {
        let mut f = FreeList::full(20, 16);
        assert_eq!(f.find(5, true), Ok(0));
        assert_eq!(f.find(17, true), Err(16));
        f.take(0, 16);
        assert_eq!(f.find(4, true), Ok(16));
        assert_eq!(f.find(5, true), Err(4));
    }
}
