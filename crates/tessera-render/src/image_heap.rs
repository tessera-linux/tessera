//! Sub-allocation of image memory out of large device blocks, with reuse of the ranges of released images.
//!
//! The logic is pure: the memory handle `M` is any `Copy` value (a `vk::DeviceMemory` in the renderer, an integer in the tests), and
//! the caller makes and frees the device blocks. Vulkan rules this relies on (Vulkan 1.3 specification):
//!
//! - An image is bound to memory once, at an offset that is a multiple of `VkMemoryRequirements::alignment` and with
//!   `offset + size <= allocation size` (`vkBindImageMemory`, valid usage). [`ImageHeap::alloc`] only returns such offsets.
//! - `vkFreeMemory` requires that no image bound to the memory is still in use by a command buffer that has not finished
//!   (valid usage of `vkFreeMemory`; the memory may be freed while the images are not yet destroyed only if they are never used
//!   again, so the renderer destroys every image of a block first). [`ImageHeap::release`] hands the block's memory back only
//!   when no image is alive in it, and the caller calls it after `vkDestroyImage` of the released image, which in live mode runs
//!   when every submission that may use the image has finished (`submit.rs`, `retire_ready`, commit `bd7e8e4`).
//! - A range whose image was destroyed may be bound to a new image. Image memory is not cleared by Vulkan either way, so a new
//!   image has the same undefined contents it has in fresh memory (the renderer moves it out of `UNDEFINED` and uploads it).
//! - Every image here is `OPTIMAL` tiling and the heap holds nothing else, so `bufferImageGranularity` does not apply.
//!
//! With reuse off (`TESSERA_IMAGE_REUSE=0`) the heap behaves as it did before: a bump pointer in each of the last four blocks, a
//! new block when none fits, nothing returned.
//!
//! // shortcut: best fit over the free ranges of every block of the memory type, first by size then by lowest offset; a heap with
//! very many holes scans them all on each allocation. What would break: allocation time with tens of thousands of holes (the
//! live run 18 released 976 images in 1,080 presents).
//! // shortcut: a block that becomes empty is returned to the device only when another block of the same memory type exists, so
//! one empty block stays to absorb the next images. What would break: a heap that shrinks to one block keeps up to 256 MiB.

use std::collections::BTreeMap;

/// Size of a new block unless one image needs more (it is then rounded up to whole MiB).
pub const BLOCK: u64 = 256 << 20;

/// `TESSERA_IMAGE_REUSE`, read once: reuse of released image memory is on unless the variable is `0`.
pub fn reuse_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_IMAGE_REUSE").is_none_or(|v| v != "0"))
}

/// Where an image's memory is: the block's id (never reused), the offset in it and the size taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    /// The block.
    pub block: u64,
    /// The offset bound to the image.
    pub offset: u64,
    /// The bytes taken (the image's required size).
    pub size: u64,
}

/// What [`ImageHeap::alloc`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found<M> {
    /// The device memory to bind to.
    pub memory: M,
    /// Where in it.
    pub place: Place,
    /// True when the range came from a released image's memory.
    pub reused: bool,
}

struct Block<M> {
    id: u64,
    memory: M,
    ty: u32,
    size: u64,
    /// Everything at or above this offset has never been handed out (or was handed back at the tail).
    used: u64,
    /// Images alive in the block.
    live: u32,
    /// Free ranges below `used`: offset to length, never adjacent to each other.
    free: BTreeMap<u64, u64>,
}

/// Counters for the memory line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Bytes of images alive (released images' bytes are not counted; with reuse off nothing is released, so this is the total handed out).
    pub live_bytes: u64,
    /// Bytes handed out since the start, released or not (the figure of the code before reuse).
    pub handed_total: u64,
    /// Bytes of the device blocks held.
    pub block_bytes: u64,
    /// Bytes in free ranges below the bump pointers, reusable at once.
    pub free_bytes: u64,
    /// Blocks held.
    pub blocks: u64,
    /// Images given memory since the start.
    pub made: u64,
    /// Images that gave their memory back.
    pub released: u64,
    /// Allocations served from a released image's range.
    pub reuses: u64,
    /// Blocks returned to the device.
    pub blocks_freed: u64,
}

/// The heap.
pub struct ImageHeap<M: Copy> {
    blocks: Vec<Block<M>>,
    next_id: u64,
    reuse: bool,
    stats: Stats,
}

impl<M: Copy> Default for ImageHeap<M> {
    fn default() -> Self {
        ImageHeap::new(reuse_enabled())
    }
}

impl<M: Copy> ImageHeap<M> {
    /// An empty heap. `reuse` false gives the behaviour before ranges were reused.
    pub fn new(reuse: bool) -> ImageHeap<M> {
        ImageHeap { blocks: Vec::new(), next_id: 0, reuse, stats: Stats::default() }
    }

    /// True when released ranges are reused.
    pub fn reuses_ranges(&self) -> bool {
        self.reuse
    }

    /// The counters.
    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// The figure a budget and the old counters compare with: bytes handed out and not given back when ranges are reused, bytes
    /// handed out since the start when they are not (nothing is ever given back then).
    pub fn handed_out(&self) -> u64 {
        if self.reuse { self.stats.live_bytes } else { self.stats.handed_total }
    }

    /// Looks for room of `size` bytes at a multiple of `align` in a block of memory type `ty`. `None` means the caller must
    /// make a block and call [`ImageHeap::alloc_in_new_block`].
    pub fn alloc(&mut self, ty: u32, size: u64, align: u64) -> Option<Found<M>> {
        let align = align.max(1);
        if self.reuse
            && let Some(f) = self.take_free_range(ty, size, align)
        {
            return Some(f);
        }
        let limit = if self.reuse { usize::MAX } else { 4 };
        let reuse = self.reuse;
        let mut gap_bytes = 0;
        let mut found = None;
        for b in self.blocks.iter_mut().rev().take(limit) {
            let at = b.used.next_multiple_of(align);
            if b.ty == ty && at + size <= b.size {
                if reuse && at > b.used {
                    // The alignment gap stays usable.
                    gap_bytes = at - b.used;
                    b.free.insert(b.used, gap_bytes);
                }
                b.used = at + size;
                b.live += 1;
                found = Some(Found { memory: b.memory, place: Place { block: b.id, offset: at, size }, reused: false });
                break;
            }
        }
        if found.is_some() {
            self.stats.free_bytes += gap_bytes;
            self.note_made(size, false);
        }
        found
    }

    /// Registers a new block of `block_bytes` made by the caller and takes `size` bytes at its start. `block_bytes` must be at
    /// least `size`.
    pub fn alloc_in_new_block(&mut self, memory: M, ty: u32, block_bytes: u64, size: u64) -> Found<M> {
        debug_assert!(block_bytes >= size);
        let id = self.next_id;
        self.next_id += 1;
        self.blocks.push(Block { id, memory, ty, size: block_bytes, used: size, live: 1, free: BTreeMap::new() });
        self.stats.block_bytes += block_bytes;
        self.stats.blocks += 1;
        self.note_made(size, false);
        Found { memory, place: Place { block: id, offset: 0, size }, reused: false }
    }

    /// Size of the block to make for an image of `size` bytes.
    pub fn block_size_for(size: u64) -> u64 {
        BLOCK.max(size.next_multiple_of(1 << 20))
    }

    fn note_made(&mut self, size: u64, reused: bool) {
        self.stats.made += 1;
        self.stats.live_bytes += size;
        self.stats.handed_total += size;
        self.stats.reuses += u64::from(reused);
    }

    fn take_free_range(&mut self, ty: u32, size: u64, align: u64) -> Option<Found<M>> {
        // Best fit: the smallest free range that holds the aligned image; ties go to the newest block, then the lowest offset.
        let mut best: Option<(u64, usize, u64, u64)> = None;
        for (bi, b) in self.blocks.iter().enumerate().rev() {
            if b.ty != ty {
                continue;
            }
            for (&r0, &rl) in &b.free {
                let at = r0.next_multiple_of(align);
                if at + size <= r0 + rl && best.is_none_or(|(len, ..)| rl < len) {
                    best = Some((rl, bi, r0, at));
                }
            }
        }
        let (rl, bi, r0, at) = best?;
        let b = &mut self.blocks[bi];
        b.free.remove(&r0);
        let (head, tail_at) = (at - r0, at + size);
        let tail = r0 + rl - tail_at;
        if head > 0 {
            b.free.insert(r0, head);
        }
        if tail > 0 {
            b.free.insert(tail_at, tail);
        }
        b.live += 1;
        self.stats.free_bytes -= size;
        let f = Found { memory: b.memory, place: Place { block: b.id, offset: at, size }, reused: true };
        self.note_made(size, true);
        Some(f)
    }

    /// An image at `place` was destroyed. With reuse on its range becomes free (joined to free neighbours; a free range that
    /// reaches the bump pointer lowers it). Returns the block's memory when the block is now empty and another block of its
    /// type exists: the caller frees it with `vkFreeMemory`. With reuse off only the counters change.
    pub fn release(&mut self, place: Place) -> Option<M> {
        self.stats.released += 1;
        self.stats.live_bytes = self.stats.live_bytes.saturating_sub(place.size);
        if !self.reuse {
            return None;
        }
        let bi = self.blocks.iter().position(|b| b.id == place.block)?;
        let b = &mut self.blocks[bi];
        b.live = b.live.saturating_sub(1);
        let (mut start, mut len) = (place.offset, place.size);
        self.stats.free_bytes += len;
        if let Some((&p0, &pl)) = b.free.range(..start).next_back()
            && p0 + pl == start
        {
            b.free.remove(&p0);
            start = p0;
            len += pl;
        }
        if let Some(&nl) = b.free.get(&(start + len)) {
            b.free.remove(&(start + len));
            len += nl;
        }
        if start + len == b.used {
            // The tail is free again: it is bump space, not a hole.
            b.used = start;
            self.stats.free_bytes -= len;
        } else {
            b.free.insert(start, len);
        }
        if b.live == 0 && b.used == 0 {
            let ty = b.ty;
            if self.blocks.iter().filter(|o| o.ty == ty).count() > 1 {
                let gone = self.blocks.remove(bi);
                self.stats.block_bytes -= gone.size;
                self.stats.blocks -= 1;
                self.stats.blocks_freed += 1;
                return Some(gone.memory);
            }
        }
        None
    }

    /// Every block's memory, removed from the heap (the end of the run).
    pub fn drain_blocks(&mut self) -> Vec<M> {
        self.stats.block_bytes = 0;
        self.stats.blocks = 0;
        self.stats.free_bytes = 0;
        self.blocks.drain(..).map(|b| b.memory).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    /// A heap that makes blocks of `BLOCK` with ids as memory handles, the way `Objects::alloc` does.
    fn take(h: &mut ImageHeap<u32>, ty: u32, size: u64, align: u64, next_mem: &mut u32) -> Found<u32> {
        if let Some(f) = h.alloc(ty, size, align) {
            return f;
        }
        *next_mem += 1;
        h.alloc_in_new_block(*next_mem, ty, ImageHeap::<u32>::block_size_for(size), size)
    }

    #[test]
    fn allocation_bumps_with_alignment() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let a = take(&mut h, 0, 1000, 256, &mut m);
        let b = take(&mut h, 0, 1000, 4096, &mut m);
        assert_eq!((a.place.offset, b.place.offset), (0, 4096));
        assert_eq!(a.memory, b.memory);
        assert_eq!(h.stats().live_bytes, 2000);
        assert_eq!(h.stats().blocks, 1);
        assert_eq!(h.stats().block_bytes, BLOCK);
        assert!(!a.reused && !b.reused);
    }

    #[test]
    fn a_released_range_is_reused_by_a_fitting_image() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let a = take(&mut h, 0, 64 * MIB, 4096, &mut m);
        let _b = take(&mut h, 0, 64 * MIB, 4096, &mut m);
        assert_eq!(h.release(a.place), None);
        assert_eq!(h.stats().free_bytes, 64 * MIB);
        let c = take(&mut h, 0, 32 * MIB, 4096, &mut m);
        assert!(c.reused);
        assert_eq!((c.place.block, c.place.offset), (a.place.block, 0));
        // The rest of the hole stays free.
        let d = take(&mut h, 0, 32 * MIB, 4096, &mut m);
        assert!(d.reused);
        assert_eq!(d.place.offset, 32 * MIB);
        assert_eq!(h.stats().free_bytes, 0);
        assert_eq!(h.stats().reuses, 2);
        assert_eq!((h.stats().made, h.stats().released), (4, 1));
        assert_eq!(h.stats().live_bytes, 128 * MIB);
    }

    #[test]
    fn a_too_small_range_is_not_reused() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let a = take(&mut h, 0, 8 * MIB, 4096, &mut m);
        let _b = take(&mut h, 0, 8 * MIB, 4096, &mut m);
        h.release(a.place);
        let c = take(&mut h, 0, 9 * MIB, 4096, &mut m);
        assert!(!c.reused);
        assert_eq!(c.place.offset, 16 * MIB);
        assert_eq!(h.stats().free_bytes, 8 * MIB);
        assert_eq!(h.stats().reuses, 0);
    }

    #[test]
    fn a_range_that_does_not_fit_after_alignment_is_not_reused() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let _a = take(&mut h, 0, 0x1000, 0x1000, &mut m);
        let b = take(&mut h, 0, 0x3000, 0x1000, &mut m);
        let _c = take(&mut h, 0, 0x1000, 0x1000, &mut m);
        h.release(b.place);
        // The hole is 0x1000..0x4000; a 0x1000 image aligned to 0x4000 would start at 0x4000, outside it.
        let d = h.alloc(0, 0x1000, 0x4000);
        let d = d.expect("bump space in the block");
        assert!(!d.reused);
        assert_eq!(d.place.offset % 0x4000, 0);
        assert!(d.place.offset >= 0x5000);
        // An image aligned to 0x1000 does fit the hole.
        let e = h.alloc(0, 0x1000, 0x1000).expect("fits");
        assert!(e.reused);
        assert_eq!(e.place.offset, 0x1000);
    }

    #[test]
    fn a_range_of_another_memory_type_is_not_reused() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let a = take(&mut h, 0, MIB, 4096, &mut m);
        let _b = take(&mut h, 0, MIB, 4096, &mut m);
        h.release(a.place);
        let c = take(&mut h, 1, MIB, 4096, &mut m);
        assert!(!c.reused);
        assert_ne!(c.memory, a.memory);
    }

    #[test]
    fn neighbours_join_and_the_tail_lowers_the_bump_pointer() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let a = take(&mut h, 0, MIB, 4096, &mut m);
        let b = take(&mut h, 0, MIB, 4096, &mut m);
        let c = take(&mut h, 0, MIB, 4096, &mut m);
        let _d = take(&mut h, 0, MIB, 4096, &mut m);
        h.release(a.place);
        h.release(c.place);
        assert_eq!(h.stats().free_bytes, 2 * MIB);
        // Releasing the middle one joins all three into one 3 MiB hole.
        h.release(b.place);
        assert_eq!(h.stats().free_bytes, 3 * MIB);
        let e = take(&mut h, 0, 3 * MIB, 4096, &mut m);
        assert!(e.reused);
        assert_eq!(e.place.offset, 0);
        assert_eq!(h.stats().free_bytes, 0);
        // Releasing the last image of the block gives its space back as bump space, not as a hole.
        let f = take(&mut h, 0, MIB, 4096, &mut m);
        assert_eq!(f.place.offset, 4 * MIB);
        h.release(f.place);
        assert_eq!(h.stats().free_bytes, 0);
        let g = take(&mut h, 0, 2 * MIB, 4096, &mut m);
        assert_eq!(g.place.offset, 4 * MIB);
        assert!(!g.reused);
    }

    #[test]
    fn the_alignment_gap_in_front_of_an_image_is_kept_and_rejoined() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let a = take(&mut h, 0, 0x1000, 0x1000, &mut m);
        let b = take(&mut h, 0, 0x1000, 0x10000, &mut m);
        assert_eq!(b.place.offset, 0x10000);
        assert_eq!(h.stats().free_bytes, 0xF000);
        h.release(b.place);
        // The gap and the image's range were one hole up to the bump pointer: all of it is bump space again.
        assert_eq!(h.stats().free_bytes, 0);
        let c = take(&mut h, 0, 0x2000, 0x1000, &mut m);
        assert_eq!(c.place.offset, 0x1000);
        assert!(!c.reused);
        let _ = a;
    }

    #[test]
    fn an_empty_block_is_returned_when_another_block_of_its_type_exists() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let a = take(&mut h, 0, 200 * MIB, 4096, &mut m);
        let b = take(&mut h, 0, 200 * MIB, 4096, &mut m);
        assert_ne!(a.place.block, b.place.block);
        assert_eq!(h.stats().blocks, 2);
        assert_eq!(h.release(a.place), Some(a.memory));
        assert_eq!(h.stats().blocks, 1);
        assert_eq!(h.stats().block_bytes, BLOCK);
        assert_eq!(h.stats().blocks_freed, 1);
        // The last block of the type stays, empty.
        assert_eq!(h.release(b.place), None);
        assert_eq!(h.stats().blocks, 1);
        assert_eq!(h.stats().live_bytes, 0);
        let c = take(&mut h, 0, 10 * MIB, 4096, &mut m);
        assert_eq!(c.memory, b.memory);
        assert_eq!(c.place.offset, 0);
    }

    #[test]
    fn an_image_larger_than_a_block_gets_a_block_of_its_own() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let a = take(&mut h, 0, 300 * MIB + 5, 4096, &mut m);
        assert_eq!(a.place.offset, 0);
        assert_eq!(h.stats().block_bytes, 301 * MIB);
    }

    #[test]
    fn with_reuse_off_nothing_is_reused_and_nothing_is_returned() {
        let mut h = ImageHeap::new(false);
        let mut m = 0;
        let a = take(&mut h, 0, 64 * MIB, 4096, &mut m);
        let b = take(&mut h, 0, 200 * MIB, 4096, &mut m);
        assert_ne!(a.place.block, b.place.block);
        assert_eq!(h.release(a.place), None);
        assert_eq!(h.release(b.place), None);
        assert_eq!(h.stats().free_bytes, 0);
        assert_eq!(h.stats().blocks, 2);
        let c = take(&mut h, 0, 64 * MIB, 4096, &mut m);
        assert!(!c.reused);
        // The bump pointer did not move back.
        assert_ne!((c.place.block, c.place.offset), (a.place.block, 0));
        assert_eq!(h.stats().reuses, 0);
        assert_eq!(h.stats().released, 2);
        assert_eq!(h.handed_out(), 64 * MIB + 200 * MIB + 64 * MIB);
    }

    #[test]
    fn with_reuse_off_only_the_last_four_blocks_are_searched_as_before() {
        let mut h = ImageHeap::new(false);
        let mut m = 0;
        // Block 0 keeps 100 MiB of bump space; four more blocks follow.
        let first = take(&mut h, 0, 156 * MIB, 4096, &mut m);
        for _ in 0..4 {
            take(&mut h, 0, 200 * MIB, 4096, &mut m);
        }
        let x = take(&mut h, 0, 100 * MIB, 4096, &mut m);
        assert_ne!(x.place.block, first.place.block);
        // With reuse on, the same sequence fills block 0.
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        let first = take(&mut h, 0, 156 * MIB, 4096, &mut m);
        for _ in 0..4 {
            take(&mut h, 0, 200 * MIB, 4096, &mut m);
        }
        let x = take(&mut h, 0, 100 * MIB, 4096, &mut m);
        assert_eq!(x.place.block, first.place.block);
    }

    #[test]
    fn drain_hands_back_every_block() {
        let mut h = ImageHeap::new(true);
        let mut m = 0;
        take(&mut h, 0, 200 * MIB, 4096, &mut m);
        take(&mut h, 0, 200 * MIB, 4096, &mut m);
        assert_eq!(h.drain_blocks(), vec![1, 2]);
        assert_eq!(h.stats().blocks, 0);
        assert_eq!(h.stats().block_bytes, 0);
    }
}
