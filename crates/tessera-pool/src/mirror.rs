//! The sparse mirror (decision D13): one sparse Vulkan buffer that covers the title's address range
//! `[base, base + span)`. Page `n` of the range is bound to the pool page that the title mapped there, so
//! the GPU sees the title's page table and any address range is contiguous for it.
//!
//! Binds are queued by `map` and `unmap` and sent by [`Mirror::flush`] in one `vkQueueBindSparse`.
//! Ordering against later submissions: each flush signals a binary semaphore; the next submission must
//! wait on it (see [`crate::Pool::take_bind_wait`]). Flushes chain, so the semaphore of the last flush
//! stands for all of them.

use crate::PoolError;
use crate::gpu::Gpu;
use ash::vk::{self, Handle};
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::time::{Duration, Instant};
use tessera_proto::PAGE_SIZE;

/// How the sparse mirror is kept up to date. The default is the original behaviour: every `map` queues
/// a bind, every `unmap` queues an unbind, binds go to the device's one queue. See
/// `experiments/sparse-queue/README.md` for what each option was measured to save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MirrorOptions {
    /// Bind on first GPU use. `map` queues nothing; [`crate::Pool::ensure_bound`] (and
    /// [`crate::Pool::gpu_view`], which calls it) queues the binds for the pages of a range that are
    /// not bound to the page the title mapped there now.
    pub lazy: bool,
    /// `unmap` queues no unbind. A bound page stays bound after the title unmaps it: a GPU read of
    /// that address then sees the old page's bytes instead of zeros. Pool memory is never freed
    /// before the pool is dropped, so the stale bind is never dangling. A later `map` of the slot
    /// replaces the bind.
    pub skip_unbinds: bool,
    /// Send binds on the device's sparse-binding-only queue ([`crate::Gpu::bind_family`]) when it has
    /// one: the call then returns at once and the driver's thread does the work. Without such a queue
    /// the device's queue is used.
    pub dedicated_queue: bool,
    /// Create the mirror with `UNIFORM_BUFFER` and `STORAGE_BUFFER` usage. Dropping them is what
    /// halves the cost of a bind with residency on RADV (Mesa `radv_buffer.c`,
    /// `RADEON_FLAG_EMULATE_SPARSE_RESIDENCY`), but shaders can then not read the mirror as a buffer.
    pub shader_buffers: bool,
}

impl Default for MirrorOptions {
    fn default() -> Self {
        MirrorOptions { lazy: false, skip_unbinds: false, dedicated_queue: false, shader_buffers: true }
    }
}

impl MirrorOptions {
    /// The combination the measurements recommend when the renderer calls `ensure_bound` (or
    /// `gpu_view`) for every range a draw reads: lazy binds, no unbinds, the dedicated queue.
    pub fn recommended() -> MirrorOptions {
        MirrorOptions { lazy: true, skip_unbinds: true, dedicated_queue: true, shader_buffers: true }
    }
}

/// Counters of the mirror's own work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MirrorStats {
    /// Page binds queued by `ensure_bound` (lazy mode).
    pub ensured_pages: u64,
    /// `ensure_bound` page checks that found the page already bound.
    pub already_bound: u64,
    /// Unbinds that `skip_unbinds` did not queue.
    pub skipped_unbinds: u64,
    /// Chunks sent by `flush_binds_paced`.
    pub paced_chunks: u64,
    /// Null binds queued for a slot that was bound (tracked) at that moment.
    pub unbinds_of_bound: u64,
    /// Maps of a slot that had a GPU bind (shared mode, lazy mirror; counted whether or not the new page
    /// differs from the bound one).
    pub remaps_after_bind: u64,
    /// `gpu_view_shared` calls.
    pub shared_views: u64,
    /// `gpu_view_shared` calls that named at least one pooled slot that was not bound to its page when
    /// the call looked.
    pub shared_unbound_at_use: u64,
}

/// What one flush did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FlushInfo {
    /// Page binds that were pending (one per page mapped or unmapped since the last flush).
    pub pending: usize,
    /// `VkSparseMemoryBind` entries sent after sorting, dropping overwritten pages and merging runs.
    pub binds: usize,
    /// Time spent in the call, including the wait when the flush was blocking.
    pub elapsed: Duration,
}

#[derive(Clone, Copy)]
struct Pending {
    offset: u64,
    memory: vk::DeviceMemory,
    memory_offset: u64,
}

/// One history entry per changed slot range, including for large contiguous maps.
pub(crate) const CPU_MAPPING_HISTORY: usize = 4096;

pub(crate) struct Mirror {
    pub(crate) buffer: vk::Buffer,
    pub(crate) base: u64,
    pub(crate) span: u64,
    pub(crate) memory_type_bits: u32,
    pub(crate) opts: MirrorOptions,
    pub(crate) stats: MirrorStats,
    /// Generation of CPU mappings inside the mirror. Private CPU aliases outside it do not affect this.
    pub(crate) cpu_epoch: u64,
    /// Oldest epoch for which all later changes are still available.
    cpu_history_floor: u64,
    /// Absolute 64 KiB slot ranges, in epoch order.
    cpu_history: VecDeque<(u64, Range<u64>)>,
    /// Shared live worlds require unbinds even when the lazy copy-only path skips them.
    pub(crate) shared: bool,
    /// Shared mode only: an unmap keeps the old bind, and a map of a bound slot rebinds it at once
    /// (`TESSERA_POOL_KEEP_BINDS=1`, see [`Mirror::note_map`]).
    pub(crate) keep_binds: bool,
    /// Tracked binds (queued or sent) by slot. The class is in bit 32, with the page index below.
    bound: HashMap<u64, u64>,
    pending: Vec<Pending>,
    /// Semaphore of the newest flush that no submission has waited on yet.
    wait: Option<vk::Semaphore>,
    /// Semaphores that earlier flushes waited on: reusable once a submission that waited on a later one
    /// has finished.
    retired: Vec<vk::Semaphore>,
    /// Semaphores handed to a submission by `take_wait` and not yet recycled.
    taken: Vec<vk::Semaphore>,
    spare: Vec<vk::Semaphore>,
    fence: vk::Fence,
}

impl Mirror {
    pub(crate) fn new(buffer: vk::Buffer, fence: vk::Fence, base: u64, span: u64, memory_type_bits: u32, opts: MirrorOptions) -> Self {
        Self { buffer, base, span, memory_type_bits, opts, stats: MirrorStats::default(), cpu_epoch: 0, cpu_history_floor: 0, cpu_history: VecDeque::new(), shared: false, keep_binds: false, bound: HashMap::new(), pending: Vec::new(), wait: None, retired: Vec::new(), taken: Vec::new(), spare: Vec::new(), fence }
    }

    pub(crate) fn enable_shared(&mut self, keep_binds: bool) {
        if !self.shared {
            self.cpu_history_floor = self.cpu_epoch;
            self.shared = true;
        }
        self.keep_binds = keep_binds;
    }

    pub(crate) fn note_cpu_mapping_changes(&mut self, ranges: impl Iterator<Item = Range<u64>>) {
        let first = self.base / PAGE_SIZE;
        let end = first + self.span / PAGE_SIZE;
        let mut ranges = ranges.map(|r| r.start.max(first)..r.end.min(end)).filter(|r| !r.is_empty()).peekable();
        if ranges.peek().is_none() {
            return;
        }
        self.cpu_epoch += 1;
        if !self.shared {
            return;
        }
        for slots in ranges {
            if self.cpu_history.len() == CPU_MAPPING_HISTORY {
                self.cpu_history_floor = self.cpu_history.pop_front().unwrap().0;
            }
            self.cpu_history.push_back((self.cpu_epoch, slots));
        }
    }

    pub(crate) fn cpu_mapping_changes_since(&self, since: u64) -> Option<impl Iterator<Item = Range<u64>> + '_> {
        if since > self.cpu_epoch || since < self.cpu_history_floor || (!self.shared && since != self.cpu_epoch) {
            return None;
        }
        let first = if since == self.cpu_epoch {
            self.cpu_history.len()
        } else {
            self.cpu_history.partition_point(|(epoch, _)| *epoch <= since)
        };
        Some(self.cpu_history.range(first..).map(|(_, slots)| slots.clone()))
    }

    /// The creation flags of the sparse buffer.
    pub(crate) fn buffer_flags(residency: bool) -> vk::BufferCreateFlags {
        let mut flags = vk::BufferCreateFlags::SPARSE_BINDING | vk::BufferCreateFlags::SPARSE_ALIASED;
        if residency {
            flags |= vk::BufferCreateFlags::SPARSE_RESIDENCY;
        }
        flags
    }

    /// The usage the sparse buffer is created with for `usage` and `opts`.
    pub(crate) fn buffer_usage(usage: vk::BufferUsageFlags, opts: &MirrorOptions) -> vk::BufferUsageFlags {
        if opts.shader_buffers { usage } else { usage & !(vk::BufferUsageFlags::UNIFORM_BUFFER | vk::BufferUsageFlags::STORAGE_BUFFER) }
    }

    /// Creates the sparse buffer. The pool's memory is exported as dma-buf, so the buffer declares that
    /// handle type (`VUID-VkSparseMemoryBind-memory-02730`). The driver is asked first
    /// ([`Gpu::external_buffer_support`]) whether this exact flags-and-usage combination can share
    /// exported memory; if not, [`PoolError::MirrorNotShareable`] is returned and the caller falls back to
    /// the plain chunk buffers.
    pub(crate) fn create(gpu: &Gpu, base: u64, span: u64, usage: vk::BufferUsageFlags, residency: bool, opts: MirrorOptions) -> Result<Mirror, PoolError> {
        if !gpu.sparse {
            return Err(PoolError::NoSparse);
        }
        let span = span.next_multiple_of(PAGE_SIZE);
        let usage = Self::buffer_usage(usage, &opts);
        let support = gpu.external_buffer_support(Self::buffer_flags(residency), usage);
        if !support.shareable() {
            return Err(PoolError::MirrorNotShareable(format!("the driver reports for a sparse buffer (residency {residency}, usage {:#x}) and dma-buf: {support:?}", usage.as_raw())));
        }
        let dev = &gpu.device;
        // SAFETY: plain creation calls on a live device; the buffer is destroyed on the error path.
        unsafe {
            let mut ext = vk::ExternalMemoryBufferCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let bci = vk::BufferCreateInfo::default().flags(Self::buffer_flags(residency)).size(span).usage(usage).sharing_mode(vk::SharingMode::EXCLUSIVE).push_next(&mut ext);
            let buffer = dev.create_buffer(&bci, None).map_err(|e| PoolError::Vulkan("vkCreateBuffer (sparse mirror)", e))?;
            let req = dev.get_buffer_memory_requirements(buffer);
            if req.alignment > PAGE_SIZE {
                dev.destroy_buffer(buffer, None);
                return Err(PoolError::Vulkan("sparse bind granularity above 64 KiB", vk::Result::ERROR_FEATURE_NOT_PRESENT));
            }
            let fence = match dev.create_fence(&vk::FenceCreateInfo::default(), None) {
                Ok(f) => f,
                Err(e) => {
                    dev.destroy_buffer(buffer, None);
                    return Err(PoolError::Vulkan("vkCreateFence", e));
                }
            };
            Ok(Mirror::new(buffer, fence, base, span, req.memory_type_bits, opts))
        }
    }

    /// True when `[address, address + len)` lies inside the mirrored range.
    pub(crate) fn contains(&self, address: u64, len: u64) -> bool {
        address >= self.base && len <= self.span && address - self.base <= self.span - len
    }

    /// Queues the binding of the page slot at `address` to `memory` at `memory_offset`.
    pub(crate) fn bind(&mut self, address: u64, memory: vk::DeviceMemory, memory_offset: u64) {
        self.pending.push(Pending { offset: address - self.base, memory, memory_offset });
    }

    /// Queues the removal of the binding of the page slot at `address`, unless the options say that
    /// unbinds are not needed. In lazy mode only a slot that was bound is unbound.
    pub(crate) fn unbind(&mut self, address: u64) {
        let slot = address / PAGE_SIZE;
        let was_bound = !self.opts.lazy || self.bound.contains_key(&slot);
        if !was_bound {
            return;
        }
        if self.opts.skip_unbinds && !self.shared {
            self.stats.skipped_unbinds += 1;
            return;
        }
        if self.shared && self.keep_binds {
            // shortcut: the slot keeps its bind to the old page after the title unmaps it, so a GPU read of
            // that address sees the old page's bytes instead of zeros. What would break: a title that unmaps
            // a range and then reads it on the GPU without mapping anything there expects zeros. The stale
            // page shows until a map of the slot rebinds it or a `gpu_view_shared` call finds the slot a
            // hole and clears it.
            self.stats.skipped_unbinds += 1;
            return;
        }
        self.unbind_shared(address);
    }

    pub(crate) fn unbind_shared(&mut self, address: u64) {
        let was_bound = self.bound.remove(&(address / PAGE_SIZE)).is_some();
        if !was_bound && self.opts.lazy {
            return;
        }
        if was_bound {
            self.stats.unbinds_of_bound += 1;
        }
        self.pending.push(Pending { offset: address - self.base, memory: vk::DeviceMemory::null(), memory_offset: 0 });
    }

    /// True when the slot at `address` is bound (queued or sent) to the page with `key`.
    pub(crate) fn is_bound_to(&self, address: u64, key: u64) -> bool {
        self.bound.get(&(address / PAGE_SIZE)) == Some(&key)
    }

    /// Called when the title maps a page (`key`, `memory`, `memory_offset`) at the slot at `address` and the
    /// mirror is lazy (a lazy map queues nothing). Counts a map of a slot that had a GPU bind. With
    /// `keep_binds` it queues the bind to the new page at once.
    ///
    /// // shortcut: the rebind is queued for every remap of a bound slot, also one whose range the GPU never
    /// reads again. What would break: nothing but extra sparse binds; the count is `ensured_pages`.
    pub(crate) fn note_map(&mut self, address: u64, key: u64, memory: vk::DeviceMemory, memory_offset: u64) {
        if !self.shared || !self.opts.lazy || !self.bound.contains_key(&(address / PAGE_SIZE)) {
            return;
        }
        self.stats.remaps_after_bind += 1;
        if self.keep_binds {
            // Always queued, not through `ensure`: a failed batch drops its queued binds (`truncate_pending`)
            // and leaves this tracking entry, and a later map of the same page must still queue its bind.
            self.bound.insert(address / PAGE_SIZE, key);
            self.pending.push(Pending { offset: address - self.base, memory, memory_offset });
            self.stats.ensured_pages += 1;
        }
    }

    pub(crate) fn unbind_if(&mut self, address: u64, key: u64) {
        if self.bound.get(&(address / PAGE_SIZE)) == Some(&key) {
            self.unbind_shared(address);
        }
    }

    /// Queues the bind of the slot at `address` to (`memory`, `memory_offset`). In lazy mode it skips
    /// slots already bound to `key`. Returns true when a bind was queued.
    pub(crate) fn ensure(&mut self, address: u64, key: u64, memory: vk::DeviceMemory, memory_offset: u64) -> bool {
        let slot = address / PAGE_SIZE;
        if self.opts.lazy && self.bound.get(&slot) == Some(&key) {
            self.stats.already_bound += 1;
            return false;
        }
        self.bound.insert(slot, key);
        self.pending.push(Pending { offset: address - self.base, memory, memory_offset });
        self.stats.ensured_pages += 1;
        true
    }

    pub(crate) fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Drops the queued binds after the first `n` (the batch rollback; nothing was sent since they were queued because the
    /// caller holds the state lock).
    pub(crate) fn truncate_pending(&mut self, n: usize) {
        self.pending.truncate(n);
    }

    fn semaphore(&mut self, gpu: &Gpu) -> Result<vk::Semaphore, PoolError> {
        if let Some(s) = self.spare.pop() {
            return Ok(s);
        }
        // SAFETY: plain creation on a live device; the semaphore is destroyed in `destroy`.
        unsafe { gpu.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }.map_err(|e| PoolError::Vulkan("vkCreateSemaphore", e))
    }

    /// Sorts the pending page binds, drops the ones a later entry overwrites and merges neighbours that
    /// are contiguous in both the mirror and the memory. Returns the bind entries and how many page
    /// binds were pending; the pending list is empty afterwards.
    pub(crate) fn stage(&mut self) -> (Vec<vk::SparseMemoryBind>, usize) {
        let pending = self.pending.len();
        // Stable sort, so that for a slot bound twice the later request is the later entry; keep the last.
        self.pending.sort_by_key(|p| p.offset);
        let mut binds: Vec<vk::SparseMemoryBind> = Vec::new();
        let mut prev: Option<Pending> = None;
        for (i, p) in self.pending.iter().enumerate() {
            if self.pending.get(i + 1).is_some_and(|n| n.offset == p.offset) {
                continue;
            }
            let merged = match (binds.last_mut(), prev) {
                (Some(last), Some(q)) if q.offset + PAGE_SIZE == p.offset && q.memory == p.memory && (p.memory.is_null() || q.memory_offset + PAGE_SIZE == p.memory_offset) => {
                    last.size += PAGE_SIZE;
                    true
                }
                _ => false,
            };
            if !merged {
                binds.push(vk::SparseMemoryBind::default().resource_offset(p.offset).size(PAGE_SIZE).memory(p.memory).memory_offset(p.memory_offset));
            }
            prev = Some(*p);
        }
        self.pending.clear();
        (binds, pending)
    }

    /// Sends the pending binds. When `blocking`, waits until they are done and signals no semaphore;
    /// otherwise the bind signals one that the next submission must wait on.
    pub(crate) fn flush(&mut self, gpu: &Gpu, blocking: bool) -> Result<FlushInfo, PoolError> {
        let start = Instant::now();
        if self.pending.is_empty() {
            return Ok(FlushInfo::default());
        }
        let (binds, pending) = self.stage();
        self.send(gpu, &binds, blocking)?;
        Ok(FlushInfo { pending, binds: binds.len(), elapsed: start.elapsed() })
    }

    /// One `vkQueueBindSparse` of `binds`. See [`Mirror::flush`] for `blocking`. A call that fails
    /// leaves the binds unsent (and, in lazy mode, still recorded as bound: the device is then lost).
    pub(crate) fn send(&mut self, gpu: &Gpu, binds: &[vk::SparseMemoryBind], blocking: bool) -> Result<(), PoolError> {
        let signal = if blocking { None } else { Some(self.semaphore(gpu)?) };
        let waits: Vec<vk::Semaphore> = self.wait.iter().copied().collect();
        let signals: Vec<vk::Semaphore> = signal.iter().copied().collect();
        let buffer_binds = [vk::SparseBufferMemoryBindInfo::default().buffer(self.buffer).binds(binds)];
        let info = [vk::BindSparseInfo::default().buffer_binds(&buffer_binds).wait_semaphores(&waits).signal_semaphores(&signals)];
        let fence = if blocking { self.fence } else { vk::Fence::null() };
        // SAFETY: the queue is used under its lock; every handle in `info` is live, and the arrays it
        // points to outlive the call. The fence is unsignalled (reset after each blocking wait).
        let result = unsafe {
            let q = if self.opts.dedicated_queue { gpu.lock_bind_queue() } else { gpu.lock_queue() };
            gpu.device.queue_bind_sparse(*q, &info, fence)
        };
        result.map_err(|e| PoolError::Vulkan("vkQueueBindSparse", e))?;
        if let Some(w) = self.wait.take() {
            self.retired.push(w);
        }
        if blocking {
            // SAFETY: the fence was submitted with the bind just above.
            unsafe {
                gpu.device.wait_for_fences(&[self.fence], true, u64::MAX).map_err(|e| PoolError::Vulkan("vkWaitForFences (bind)", e))?;
                gpu.device.reset_fences(&[self.fence]).map_err(|e| PoolError::Vulkan("vkResetFences", e))?;
            }
            // The bind has finished, so the semaphore it waited on can be signalled again.
            self.spare.append(&mut self.retired);
        } else {
            self.wait = signal;
        }
        Ok(())
    }

    /// Hands out the semaphore that the next submission must wait on, if a flush signalled one.
    ///
    /// // shortcut: a flush after `take_wait` does not wait on the taken semaphore (a binary semaphore
    /// can be waited on once, by the submission). Two binds of the same range with a submission
    /// between them are then ordered only by the queue. What would break: a rebind overtaking the
    /// earlier bind on a driver that reorders binds; not seen on this driver, not tested.
    pub(crate) fn take_wait(&mut self) -> Option<vk::Semaphore> {
        self.wait.take().inspect(|&s| self.taken.push(s))
    }

    /// Takes back every semaphore once the submission that waited on them has finished.
    pub(crate) fn recycle(&mut self) {
        self.spare.append(&mut self.taken);
        self.spare.append(&mut self.retired);
    }

    pub(crate) fn destroy(&mut self, gpu: &Gpu) {
        // SAFETY: the caller has waited for the device to be idle; nothing uses these objects now.
        unsafe {
            for s in self.spare.drain(..).chain(self.retired.drain(..)).chain(self.taken.drain(..)).chain(self.wait.take()) {
                gpu.device.destroy_semaphore(s, None);
            }
            gpu.device.destroy_fence(self.fence, None);
            gpu.device.destroy_buffer(self.buffer, None);
        }
    }
}
