//! The page pool (architecture section 5).
//!
//! The pool is Vulkan memory the driver owns, exported as a file descriptor and mapped into the process
//! in 64 KiB pages at addresses the caller chooses. The GPU reaches the same bytes through a buffer bound
//! to the same allocation, so the CPU and the GPU share one copy.
//!
//! A class ([`PageClass::S`], system memory; [`PageClass::V`], video memory the CPU can map) is a list of
//! chunks. A chunk is one Vulkan allocation of at most 4 GiB minus 64 KiB with its own plain buffer;
//! chunks are made when the first page inside them is handed out. A [`PageIndex`] is one number per
//! class; its chunk is `index / pages_per_chunk`. A run handed out by [`Pool::alloc_pages`] may cross chunk
//! boundaries (every chunk it touches is made); every user of a page works out the chunk per page, so the
//! run is contiguous in page numbers and in the title's address space, not in one buffer.
//! [`Pool::alloc_pages_in_chunk`] gives a run that lies inside one chunk and so is contiguous in one buffer.
//!
//! Two ways for the GPU to reach a title address:
//!
//! - [`Pool::resolve`] turns a range into pieces of the plain chunk buffers (the fallback of
//!   architecture 5.3: a range that crosses pieces needs a copy).
//! - With a mirror configured ([`PoolConfig::mirror_span`]), every `map` also queues a sparse bind into
//!   one sparse buffer that covers the title's range, and [`Pool::gpu_view`] gives a buffer and offset for
//!   any range of it. [`Pool::flush_binds`] sends the queued binds and must be followed by a wait on the
//!   semaphore of [`Pool::take_bind_wait`] in the next submission.
//!
//! The pool never creates address space. The caller reserves it (on Linux with [`reserve`], inside Wine
//! with `VirtualAlloc`) and the pool maps over it with `MAP_FIXED`.

mod addr;
mod batch;
pub mod extents;
mod freelist;
pub mod gpu;
mod mirror;
mod table;

pub use addr::{release, reserve};
pub use ash::vk;
pub use gpu::{ExternalSupport, Gpu, HostBuffer, judge_external};
pub use batch::{BatchError, MapRequest, PoolCounters, PoolSnapshot};
pub use mirror::{FlushInfo, MirrorOptions, MirrorStats};
pub use tessera_proto::{PAGE_SIZE, PageClass, PageIndex};

use freelist::FreeList;
use mirror::Mirror;
use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard};
use table::{PageTable, SLOT_LIMIT};

const PAGE: u64 = PAGE_SIZE;

/// The largest chunk: 4 GiB minus 64 KiB, inside the 0xfffffffc this driver reports as the largest
/// allocation.
pub const MAX_CHUNK_BYTES: u64 = (4 << 30) - PAGE;

/// Usage of the chunk buffers and the mirror before the device-address bit (see [`buffer_usage`]).
const BUFFER_USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::TRANSFER_SRC.as_raw()
        | vk::BufferUsageFlags::TRANSFER_DST.as_raw()
        | vk::BufferUsageFlags::VERTEX_BUFFER.as_raw()
        | vk::BufferUsageFlags::INDEX_BUFFER.as_raw()
        | vk::BufferUsageFlags::UNIFORM_BUFFER.as_raw()
        | vk::BufferUsageFlags::STORAGE_BUFFER.as_raw()
        | vk::BufferUsageFlags::INDIRECT_BUFFER.as_raw(),
);

/// The usage the pool gives its buffers on `gpu`: the transfer, vertex, index, uniform, storage and
/// indirect bits, plus `SHADER_DEVICE_ADDRESS` when the device has the feature enabled (the renderer
/// asks the mirror's address, `VUID-VkBufferDeviceAddressInfo-buffer-02601`).
pub fn buffer_usage(gpu: &Gpu) -> vk::BufferUsageFlags {
    if gpu.buffer_device_address { BUFFER_USAGE | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS } else { BUFFER_USAGE }
}

/// What went wrong in the pool.
#[derive(Debug, thiserror::Error)]
pub enum PoolError {
    /// No usable Vulkan device or loader.
    #[error("Vulkan is not usable: {0}")]
    NoVulkan(String),
    /// A Vulkan call failed.
    #[error("{0} failed: {1}")]
    Vulkan(&'static str, vk::Result),
    /// The device has no memory type with the properties a class needs.
    #[error("the device has no memory type for class {0:?}")]
    NoMemoryType(PageClass),
    /// The device has no host-visible coherent memory for a staging buffer.
    #[error("the device has no host-visible coherent memory")]
    NoHostMemory,
    /// The class was configured with zero bytes.
    #[error("class {0:?} has no pages")]
    NoSuchClass(PageClass),
    /// A chunk is larger than one allocation can be.
    #[error("class {class:?} wants chunks of {wanted} bytes, one allocation holds at most {max}")]
    TooLarge {
        /// The class.
        class: PageClass,
        /// Bytes asked for.
        wanted: u64,
        /// The device's limit.
        max: u64,
    },
    /// No run of free pages is long enough (for [`Pool::alloc_pages_in_chunk`] the run must lie inside one chunk).
    #[error("no run of {wanted} free pages in class {class:?} (longest is {largest})")]
    OutOfPages {
        /// The class.
        class: PageClass,
        /// Pages asked for.
        wanted: u32,
        /// The longest free run that could have been used (for `alloc_pages_in_chunk`, inside one chunk).
        largest: u32,
    },
    /// A page index is outside its class.
    #[error("page {page} is outside class {class:?} ({pages} pages)")]
    PageOutOfRange {
        /// The class.
        class: PageClass,
        /// The index.
        page: u32,
        /// Pages in the class.
        pages: u32,
    },
    /// A page was used that is not allocated.
    #[error("page {page} of class {class:?} is not allocated")]
    NotAllocated {
        /// The class.
        class: PageClass,
        /// The index.
        page: u32,
    },
    /// A page cannot be freed while it is mapped.
    #[error("page {page} of class {class:?} is still mapped at {address:#x}")]
    StillMapped {
        /// The class.
        class: PageClass,
        /// The index.
        page: u32,
        /// One address that shows the page.
        address: u64,
    },
    /// The sparse mirror was asked for on a device or queue that cannot bind sparse memory.
    #[error("the device or queue cannot bind sparse buffers")]
    NoSparse,
    /// The driver does not offer a sparse buffer that can share dma-buf exported memory with the chunk
    /// buffers. [`Pool::with_gpu_options`] does not return this: it makes the pool without a mirror and
    /// keeps the text for [`Pool::mirror_fallback`].
    #[error("no sparse mirror can share the pool's exported memory: {0}")]
    MirrorNotShareable(String),
    /// The driver cannot export the pool's buffers as dma-buf with this usage.
    #[error("the driver cannot export buffers with usage {usage:#x} as dma-buf (class {class:?})")]
    NotExportable {
        /// The class.
        class: PageClass,
        /// The buffer usage that was asked.
        usage: u32,
    },
    /// A mirror call on a pool created without a mirror.
    #[error("the pool has no sparse mirror")]
    NoMirror,
    /// A range lies partly or wholly outside the mirrored address range.
    #[error("range {address:#x} + {len:#x} is outside the mirrored range")]
    OutsideMirror {
        /// First address.
        address: u64,
        /// Length in bytes.
        len: u64,
    },
    /// An address is not 64 KiB aligned, is null, or is above the 47-bit user range.
    #[error("address {0:#x} is null, not 64 KiB aligned or out of range")]
    BadAddress(u64),
    /// A page of the range is not mapped.
    #[error("address {0:#x} is not mapped to a pool page")]
    Unmapped(u64),
    /// A range of length zero was given.
    #[error("empty range")]
    EmptyRange,
    /// `mmap` failed.
    #[error("mmap at {address:#x}: {source}")]
    Mmap {
        /// Where the mapping was meant to go.
        address: u64,
        /// The operating system's answer.
        source: std::io::Error,
    },
}

/// How much of each class to create, and the optional sparse mirror.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolConfig {
    /// Bytes of class S.
    pub s_bytes: u64,
    /// Bytes of class V.
    pub v_bytes: u64,
    /// Bytes of one chunk; 0 means [`MAX_CHUNK_BYTES`]. Rounded down to whole pages. Small values make
    /// tests cross chunks with small pools.
    pub chunk_bytes: u64,
    /// First address of the range the sparse mirror covers (64 KiB aligned). Ignored when
    /// `mirror_span` is 0.
    pub mirror_base: u64,
    /// Bytes of the range the sparse mirror covers; 0 creates no mirror.
    pub mirror_span: u64,
    /// Create the sparse buffer without `SPARSE_RESIDENCY`. Measured on this driver: binds then cost
    /// about half (4,096 binds: about 80 ms against about 170 ms), but the specification then requires
    /// every page the GPU touches to be bound, and holes in the range must not be read.
    pub mirror_no_residency: bool,
}

/// A run of contiguous pages of one class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRun {
    /// The class.
    pub class: PageClass,
    /// The first page.
    pub first: PageIndex,
    /// How many pages.
    pub count: u32,
}

impl PageRun {
    /// The pages of the run, in order.
    pub fn pages(&self) -> impl Iterator<Item = PageIndex> + use<> {
        let first = self.first.0;
        (0..self.count).map(move |i| PageIndex(first + i))
    }
}

/// A piece of a resolved range: contiguous in the title's address space and in the pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    /// The title address of the first byte.
    pub address: u64,
    /// The class that holds the bytes.
    pub class: PageClass,
    /// The chunk's buffer.
    pub buffer: vk::Buffer,
    /// The byte offset of the first byte inside the buffer.
    pub offset: u64,
    /// The length in bytes.
    pub len: u64,
}

/// The answer to [`Pool::resolve`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// The whole range is one run of the pool: the GPU can use `buffer` at `offset` directly.
    Contiguous(Segment),
    /// The range crosses runs, aliases, chunks or classes; the pieces are in address order.
    Scattered(Vec<Segment>),
}

impl Resolved {
    /// True for [`Resolved::Contiguous`].
    pub fn contiguous(&self) -> bool {
        matches!(self, Resolved::Contiguous(_))
    }

    /// The pieces, in address order.
    pub fn segments(&self) -> &[Segment] {
        match self {
            Resolved::Contiguous(s) => std::slice::from_ref(s),
            Resolved::Scattered(v) => v,
        }
    }
}

/// What to put back over unmapped slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restore {
    /// Anonymous memory with no access: the address space stays reserved.
    NoAccess,
    /// Anonymous read-write memory: what the area was when the caller committed it (inside Wine).
    ReadWrite,
    /// Touch nothing in the address space; only forget the pages (and queue the sparse unbinds). For
    /// address space that someone else has already taken back, such as after Wine freed it.
    Forget,
}

/// Counters, for logs and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// `mmap` calls made to map pages.
    pub map_calls: u64,
    /// Pages mapped (a page mapped twice counts twice).
    pub pages_mapped: u64,
    /// Pages unmapped.
    pub pages_unmapped: u64,
    /// Chunks created so far, both classes.
    pub chunks: u64,
    /// Calls of `flush_binds` that sent something.
    pub flushes: u64,
    /// Sparse bind entries sent, after merging.
    pub binds_sent: u64,
}

struct Chunk {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    fd: OwnedFd,
}

struct ClassData {
    /// Pages in a full chunk.
    chunk_pages: u32,
    /// Pages of the class in all.
    pages: u32,
    /// Index = chunk number; `None` until the first page inside is handed out.
    chunks: Vec<Option<Chunk>>,
    /// Free runs; they merge across chunk boundaries.
    free: FreeList,
    allocated: Vec<bool>,
    /// How many address slots show each page.
    mapped: Vec<u32>,
    /// The first address slot that shows each page (0 for none; slot 0 cannot be mapped).
    first_slot: Vec<u64>,
    /// The other slots of pages that are mapped more than once.
    more_slots: HashMap<u32, Vec<u64>>,
}

impl ClassData {
    fn chunk_len(&self, chunk: u32) -> u32 {
        (self.pages - chunk * self.chunk_pages).min(self.chunk_pages)
    }

    /// Marks `[first, first + count)` allocated and takes it off the free list. The caller found the run with
    /// `free.find` and made its chunks.
    fn take_run(&mut self, first: u32, count: u32) {
        self.free.take(first, count);
        for p in first..first + count {
            self.allocated[p as usize] = true;
        }
    }

    /// Frees `[first, first + count)`. Fails, changing nothing, if a page is not allocated or is mapped.
    fn release_run(&mut self, class: PageClass, first: u32, count: u32) -> Result<(), PoolError> {
        let end = first.checked_add(count).filter(|&e| e <= self.pages).ok_or(PoolError::PageOutOfRange { class, page: first.saturating_add(count), pages: self.pages })?;
        for p in first..end {
            if !self.allocated[p as usize] {
                return Err(PoolError::NotAllocated { class, page: p });
            }
            if self.mapped[p as usize] > 0 {
                return Err(PoolError::StillMapped { class, page: p, address: self.first_slot[p as usize] * PAGE });
            }
        }
        if count == 0 {
            return Ok(());
        }
        for p in first..end {
            self.allocated[p as usize] = false;
        }
        self.free.give(first, count);
        Ok(())
    }

    fn add_slot(&mut self, page: u32, slot: u64) {
        self.mapped[page as usize] += 1;
        if self.first_slot[page as usize] == 0 {
            self.first_slot[page as usize] = slot;
        } else {
            self.more_slots.entry(page).or_default().push(slot);
        }
    }

    fn remove_slot(&mut self, page: u32, slot: u64) {
        self.mapped[page as usize] -= 1;
        if self.first_slot[page as usize] == slot {
            let next = self.more_slots.get_mut(&page).and_then(Vec::pop);
            self.first_slot[page as usize] = next.unwrap_or(0);
            if self.more_slots.get(&page).is_some_and(Vec::is_empty) {
                self.more_slots.remove(&page);
            }
        } else if let Some(v) = self.more_slots.get_mut(&page) {
            if let Some(i) = v.iter().position(|&s| s == slot) {
                v.swap_remove(i);
            }
            if v.is_empty() {
                self.more_slots.remove(&page);
            }
        }
    }
}

struct State {
    classes: [Option<ClassData>; 2],
    /// Address slot (address / 64 KiB) to the page it shows.
    table: PageTable,
    mirror: Option<Mirror>,
    /// Why a requested mirror was not made ([`PoolError::MirrorNotShareable`]).
    mirror_fallback: Option<String>,
    /// First address and length of the range the mirror covers; the range that batch prevalidation checks
    /// (set from the mirror when one was made).
    mirror_span: Option<(u64, u64)>,
    stats: PoolStats,
    /// Batch, forget, time and failure counters, and the epoch (see [`PoolCounters`]).
    counters: PoolCounters,
}

/// The pool. Methods take `&self`; a mutex guards the free lists, the page table and the bind queue.
// shortcut: one mutex covers everything, including `resolve`. Many translate workers calling `resolve`
// at once would contend on it; a read-write lock around the page table alone would fix that.
pub struct Pool {
    gpu: Option<Arc<Gpu>>,
    state: Mutex<State>,
    /// Held for the whole of `flush_binds_paced`; ordinary flushes take it too, so that no bind
    /// overtakes a chunk that is still to be sent.
    paced: Mutex<()>,
}

fn class_flags(class: PageClass) -> (vk::MemoryPropertyFlags, vk::MemoryPropertyFlags) {
    match class {
        // Video memory the CPU can map.
        PageClass::V => (vk::MemoryPropertyFlags::DEVICE_LOCAL | vk::MemoryPropertyFlags::HOST_VISIBLE, vk::MemoryPropertyFlags::empty()),
        // The driver's system memory, cached.
        PageClass::S => (vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_CACHED, vk::MemoryPropertyFlags::DEVICE_LOCAL),
    }
}

impl Pool {
    /// Creates a device and the pool on it.
    pub fn new(config: &PoolConfig) -> Result<Pool, PoolError> {
        Pool::with_gpu(Gpu::new()?, config)
    }

    /// Creates the pool on a device that already exists. The first chunk of each class is made now.
    pub fn with_gpu(gpu: Arc<Gpu>, config: &PoolConfig) -> Result<Pool, PoolError> {
        Pool::with_gpu_options(gpu, config, &MirrorOptions::default())
    }

    /// Like [`Pool::new`], with options for how the sparse mirror is kept up to date. (The options are
    /// not in [`PoolConfig`] because that struct is built field by field by callers.)
    pub fn new_with_options(config: &PoolConfig, options: &MirrorOptions) -> Result<Pool, PoolError> {
        Pool::with_gpu_options(Gpu::new()?, config, options)
    }

    /// Like [`Pool::with_gpu`], with options for the sparse mirror. They have no effect without a mirror.
    pub fn with_gpu_options(gpu: Arc<Gpu>, config: &PoolConfig, options: &MirrorOptions) -> Result<Pool, PoolError> {
        let chunk_bytes = match config.chunk_bytes {
            0 => MAX_CHUNK_BYTES,
            n => (n / PAGE * PAGE).max(PAGE),
        };
        let usage = buffer_usage(&gpu);
        let mut mirror_fallback = None;
        let mirror = if config.mirror_span > 0 {
            let base = config.mirror_base;
            let end = base.checked_add(config.mirror_span.next_multiple_of(PAGE));
            if base == 0 || !base.is_multiple_of(PAGE) || end.is_none_or(|e| e / PAGE > SLOT_LIMIT) {
                return Err(PoolError::BadAddress(base));
            }
            // Chunk memory that must be a dedicated allocation cannot also be bound to the sparse buffer.
            let chunks = gpu.external_buffer_support(vk::BufferCreateFlags::empty(), usage);
            if !chunks.exportable {
                return Err(PoolError::NotExportable { class: PageClass::S, usage: usage.as_raw() });
            }
            if chunks.dedicated_only {
                mirror_fallback = Some("the driver wants dedicated allocations for exported chunk buffers".to_string());
                None
            } else {
                match Mirror::create(&gpu, base, config.mirror_span, usage, !config.mirror_no_residency, *options) {
                    Ok(m) => Some(m),
                    Err(PoolError::MirrorNotShareable(why)) => {
                        mirror_fallback = Some(why);
                        None
                    }
                    Err(e) => return Err(e),
                }
            }
        } else {
            None
        };
        let mirror_span = mirror.as_ref().map(|m| (m.base, m.span));
        let mut state = State { classes: [None, None], table: PageTable::new(), mirror, mirror_fallback, mirror_span, stats: PoolStats::default(), counters: PoolCounters::default() };
        let mirror_bits = state.mirror.as_ref().map_or(!0, |m| m.memory_type_bits);
        let built = (|| {
            for (class, bytes) in [(PageClass::S, config.s_bytes), (PageClass::V, config.v_bytes)] {
                if bytes > 0 {
                    state.classes[class.index()] = Some(Self::create_class(&gpu, class, bytes, chunk_bytes, mirror_bits, &mut state.stats)?);
                }
            }
            Ok(())
        })();
        let pool = Pool { gpu: Some(gpu), state: Mutex::new(state), paced: Mutex::new(()) };
        built.map(|()| pool)
    }

    fn create_class(gpu: &Arc<Gpu>, class: PageClass, bytes: u64, chunk_bytes: u64, mirror_bits: u32, stats: &mut PoolStats) -> Result<ClassData, PoolError> {
        if chunk_bytes > gpu.max_allocation {
            return Err(PoolError::TooLarge { class, wanted: chunk_bytes, max: gpu.max_allocation });
        }
        let pages = bytes.div_ceil(PAGE);
        if pages >= (1 << 31) - 1 {
            return Err(PoolError::TooLarge { class, wanted: bytes, max: ((1u64 << 31) - 2) * PAGE });
        }
        let pages = pages as u32;
        let chunk_pages = (chunk_bytes / PAGE).min(pages as u64) as u32;
        let nchunks = pages.div_ceil(chunk_pages);
        let mut c = ClassData {
            chunk_pages,
            pages,
            chunks: (0..nchunks).map(|_| None).collect(),
            free: FreeList::full(pages, chunk_pages),
            allocated: vec![false; pages as usize],
            mapped: vec![0; pages as usize],
            first_slot: vec![0; pages as usize],
            more_slots: HashMap::new(),
        };
        let first = Self::create_chunk(gpu, class, c.chunk_len(0) as u64 * PAGE, mirror_bits)?;
        c.chunks[0] = Some(first);
        stats.chunks += 1;
        Ok(c)
    }

    fn create_chunk(gpu: &Arc<Gpu>, class: PageClass, size: u64, extra_type_bits: u32) -> Result<Chunk, PoolError> {
        let dev = &gpu.device;
        let usage = buffer_usage(gpu);
        let support = gpu.external_buffer_support(vk::BufferCreateFlags::empty(), usage);
        if !support.exportable {
            return Err(PoolError::NotExportable { class, usage: usage.as_raw() });
        }
        // SAFETY: plain creation calls on a live device; each created object is destroyed on the error
        // paths below, and handed to the `Chunk` (destroyed in `Pool::drop`) on success.
        unsafe {
            let mut ext = vk::ExternalMemoryBufferCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let bci = vk::BufferCreateInfo::default().size(size).usage(usage).sharing_mode(vk::SharingMode::EXCLUSIVE).push_next(&mut ext);
            let buffer = dev.create_buffer(&bci, None).map_err(|e| PoolError::Vulkan("vkCreateBuffer", e))?;
            let req = dev.get_buffer_memory_requirements(buffer);
            let (want, not) = class_flags(class);
            let Some(ty) = gpu.find_memory_type(req.memory_type_bits & extra_type_bits, want, not) else {
                dev.destroy_buffer(buffer, None);
                return Err(PoolError::NoMemoryType(class));
            };
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut flags = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
            let mut mai = vk::MemoryAllocateInfo::default().allocation_size(req.size.max(size)).memory_type_index(ty).push_next(&mut export);
            if gpu.buffer_device_address {
                mai = mai.push_next(&mut flags);
            }
            if support.dedicated_only {
                mai = mai.push_next(&mut dedicated);
            }
            let memory = match dev.allocate_memory(&mai, None) {
                Ok(m) => m,
                Err(e) => {
                    dev.destroy_buffer(buffer, None);
                    return Err(PoolError::Vulkan("vkAllocateMemory (pool)", e));
                }
            };
            if let Err(e) = dev.bind_buffer_memory(buffer, memory, 0) {
                dev.free_memory(memory, None);
                dev.destroy_buffer(buffer, None);
                return Err(PoolError::Vulkan("vkBindBufferMemory", e));
            }
            let fd = match gpu.export_dma_buf(memory) {
                Ok(fd) => fd,
                Err(e) => {
                    dev.free_memory(memory, None);
                    dev.destroy_buffer(buffer, None);
                    return Err(PoolError::Vulkan("vkGetMemoryFdKHR", e));
                }
            };
            Ok(Chunk { buffer, memory, fd })
        }
    }

    /// Why the sparse mirror that [`PoolConfig::mirror_span`] asked for was not made, if that happened:
    /// the driver does not offer a sparse buffer that can share the pool's exported memory (the
    /// plain-chunk-buffer fallback of architecture 5.3 is then all there is: [`Pool::resolve`]).
    pub fn mirror_fallback(&self) -> Option<String> {
        self.lock().mirror_fallback.clone()
    }

    /// The Vulkan device the pool lives on.
    pub fn gpu(&self) -> &Arc<Gpu> {
        self.gpu.as_ref().expect("a Vulkan operation requires a GPU-backed pool")
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The number of pages in a class (0 if the class was left out).
    pub fn class_pages(&self, class: PageClass) -> u32 {
        self.lock().classes[class.index()].as_ref().map_or(0, |c| c.pages)
    }

    /// The pages in a full chunk of a class (0 if the class was left out).
    pub fn pages_per_chunk(&self, class: PageClass) -> u32 {
        self.lock().classes[class.index()].as_ref().map_or(0, |c| c.chunk_pages)
    }

    /// The plain buffer of chunk number `chunk` of a class, if the chunk exists yet.
    pub fn chunk_buffer(&self, class: PageClass, chunk: u32) -> Option<vk::Buffer> {
        self.lock().classes[class.index()].as_ref()?.chunks.get(chunk as usize)?.as_ref().map(|c| c.buffer)
    }

    /// The buffer of the first chunk of a class. With the default chunk size and a class of less than
    /// 4 GiB this is the buffer of the whole class.
    pub fn class_buffer(&self, class: PageClass) -> Option<vk::Buffer> {
        self.chunk_buffer(class, 0)
    }

    /// The pool epoch: rises by one for every call that changed at least one slot (`map_pages`, `map_batch`,
    /// `unmap`, `forget_ranges`), under the state lock. Step B reads it to know that a mapping changed.
    pub fn epoch(&self) -> u64 {
        self.lock().counters.epoch
    }

    /// A copy of the counters.
    pub fn stats(&self) -> PoolStats {
        self.lock().stats
    }

    /// The pool page that the 64 KiB slot containing `address` shows, if any.
    pub fn page_at(&self, address: u64) -> Option<(PageClass, PageIndex)> {
        self.lock().table.get(address / PAGE)
    }

    /// Gives a scoped lookup of CPU mappings and their generation inside the mirror. Pool mapping changes
    /// wait for the callback to finish. The callback must not call back into this pool.
    pub fn with_cpu_mappings<R>(&self, f: impl FnOnce(u64, &dyn Fn(u64) -> Option<(PageClass, PageIndex)>) -> R) -> R {
        let st = self.lock();
        f(st.mirror.as_ref().map_or(0, |m| m.cpu_epoch), &|address| st.table.get(address / PAGE))
    }

    /// Like [`Pool::with_cpu_mappings`], with the mapping changes after `since` from the same snapshot.
    /// The iterator gives absolute 64 KiB slot ranges (end exclusive), which may overlap. `None` means
    /// callers must treat all slots as changed because the complete history is unavailable.
    pub fn with_cpu_mapping_changes<R>(
        &self,
        since: u64,
        f: impl FnOnce(u64, Option<&mut dyn Iterator<Item = std::ops::Range<u64>>>, &dyn Fn(u64) -> Option<(PageClass, PageIndex)>) -> R,
    ) -> R {
        let st = self.lock();
        let epoch = st.mirror.as_ref().map_or(0, |m| m.cpu_epoch);
        let mut changes = st.mirror.as_ref().and_then(|m| m.cpu_mapping_changes_since(since));
        f(epoch, changes.as_mut().map(|ranges| ranges as &mut dyn Iterator<Item = _>), &|address| st.table.get(address / PAGE))
    }

    /// Enables strict unbinds for the shared live mirror. Call when attaching a shared renderer.
    ///
    /// `TESSERA_POOL_KEEP_BINDS=1` (default off) also turns on [`Pool::set_keep_binds`].
    pub fn enable_shared_mirror(&self) {
        let keep = std::env::var_os("TESSERA_POOL_KEEP_BINDS").is_some_and(|v| v == "1");
        if let Some(m) = self.lock().mirror.as_mut() {
            m.enable_shared(keep);
        }
    }

    /// In shared mode, keeps the old bind when the title unmaps a slot and rebinds a bound slot to the new
    /// page when the title maps one. Has no effect before [`Pool::enable_shared_mirror`] (which resets it
    /// from the environment) or on a mirror that is not lazy.
    pub fn set_keep_binds(&self, keep: bool) {
        if let Some(m) = self.lock().mirror.as_mut() {
            m.keep_binds = keep;
        }
    }

    /// True once [`Pool::enable_shared_mirror`] has run on this pool's mirror.
    pub fn shared_mirror(&self) -> bool {
        self.lock().mirror.as_ref().is_some_and(|m| m.shared)
    }

    /// How many 64 KiB address slots show a page now.
    pub fn mapped_slots(&self) -> u64 {
        self.lock().table.live()
    }

    /// The addresses (of 64 KiB slots) that show a page, in no particular order.
    pub fn mappings_of(&self, class: PageClass, page: PageIndex) -> Vec<u64> {
        let st = self.lock();
        let Some(c) = st.classes[class.index()].as_ref() else { return Vec::new() };
        if page.0 >= c.pages || c.mapped[page.0 as usize] == 0 {
            return Vec::new();
        }
        let first = c.first_slot[page.0 as usize];
        std::iter::once(first).chain(c.more_slots.get(&page.0).into_iter().flatten().copied()).map(|s| s * PAGE).collect()
    }

    /// Takes `count` consecutive free pages of `class` (the lowest run that fits). The run may cross chunk
    /// boundaries; every chunk it touches that does not exist yet is created first, and no page is taken if
    /// a chunk cannot be created. A caller that needs one buffer under the whole run uses
    /// [`Pool::alloc_pages_in_chunk`].
    pub fn alloc_pages(&self, class: PageClass, count: u32) -> Result<PageRun, PoolError> {
        self.alloc_inner(class, count, false)
    }

    /// Like [`Pool::alloc_pages`], but the run lies inside one chunk, so `count` is at most the pages of a
    /// chunk and the run is contiguous in the buffer of [`Pool::chunk_buffer`].
    pub fn alloc_pages_in_chunk(&self, class: PageClass, count: u32) -> Result<PageRun, PoolError> {
        self.alloc_inner(class, count, true)
    }

    fn alloc_inner(&self, class: PageClass, count: u32, in_chunk: bool) -> Result<PageRun, PoolError> {
        if count == 0 {
            return Err(PoolError::EmptyRange);
        }
        let mut st = self.lock();
        let st = &mut *st;
        let mirror_bits = st.mirror.as_ref().map_or(!0, |m| m.memory_type_bits);
        let c = st.classes[class.index()].as_mut().ok_or(PoolError::NoSuchClass(class))?;
        let first = c.free.find(count, in_chunk).map_err(|largest| PoolError::OutOfPages { class, wanted: count, largest })?;
        for chunk in first / c.chunk_pages..=(first + count - 1) / c.chunk_pages {
            if c.chunks[chunk as usize].is_none() {
                let made = Self::create_chunk(self.gpu(), class, c.chunk_len(chunk) as u64 * PAGE, mirror_bits)?;
                c.chunks[chunk as usize] = Some(made);
                st.stats.chunks += 1;
            }
        }
        c.take_run(first, count);
        Ok(PageRun { class, first: PageIndex(first), count })
    }

    /// Returns a run to the free list. Fails, changing nothing, if a page is not allocated or is mapped.
    pub fn free_pages(&self, run: PageRun) -> Result<(), PoolError> {
        let mut st = self.lock();
        let class = run.class;
        let c = st.classes[class.index()].as_mut().ok_or(PoolError::NoSuchClass(class))?;
        c.release_run(class, run.first.0, run.count)
    }

    /// Maps a run at `address`: slot `i` shows page `run.first + i`.
    ///
    /// # Safety
    /// See [`Pool::map_pages`].
    pub unsafe fn map_run(&self, run: PageRun, address: *mut u8) -> Result<(), PoolError> {
        let pages: Vec<PageIndex> = run.pages().collect();
        // SAFETY: the caller's guarantee is passed on.
        unsafe { self.map_pages(run.class, &pages, address) }
    }

    /// Maps `pages` of `class` at consecutive 64 KiB slots from `address`: slot `i` shows `pages[i]`.
    /// Neighbouring pages that are also neighbours in one chunk share one `mmap`. A slot that already
    /// shows a page is replaced. A page may be mapped at any number of addresses.
    ///
    /// With a mirror, a range inside the mirrored range also queues one sparse bind per page (sent by
    /// [`Pool::flush_binds`]); a range that is only partly inside is refused. A range outside the
    /// mirrored range is mapped and not bound.
    ///
    /// If a mapping fails, the slots before it stay mapped and the error is returned.
    ///
    /// # Safety
    /// `address` to `address + pages.len() * 64 KiB` must be address space the caller owns and no one
    /// else is using: the call replaces whatever is mapped there (`MAP_FIXED`).
    pub unsafe fn map_pages(&self, class: PageClass, pages: &[PageIndex], address: *mut u8) -> Result<(), PoolError> {
        // SAFETY: the caller's guarantee is passed on.
        unsafe { self.lock().map_pages_counted(class, pages, address) }
    }

    /// # Safety
    /// As [`Pool::map_pages`]; `st` is the locked state.
    pub(crate) unsafe fn map_pages_in(st: &mut State, class: PageClass, pages: &[PageIndex], address: *mut u8) -> Result<(), PoolError> {
        let base = address as u64;
        if base == 0 || !base.is_multiple_of(PAGE) {
            return Err(PoolError::BadAddress(base));
        }
        if pages.is_empty() {
            return Err(PoolError::EmptyRange);
        }
        let len = pages.len() as u64 * PAGE;
        if (base / PAGE).checked_add(pages.len() as u64).is_none_or(|e| e > SLOT_LIMIT) {
            return Err(PoolError::BadAddress(base));
        }
        let in_mirror = match st.mirror.as_ref() {
            Some(m) if m.contains(base, len) => true,
            Some(m) if base < m.base + m.span && base + len > m.base => return Err(PoolError::OutsideMirror { address: base, len }),
            _ => false,
        };
        {
            let c = st.classes[class.index()].as_ref().ok_or(PoolError::NoSuchClass(class))?;
            for p in pages {
                if p.0 >= c.pages {
                    return Err(PoolError::PageOutOfRange { class, page: p.0, pages: c.pages });
                }
                if !c.allocated[p.0 as usize] {
                    return Err(PoolError::NotAllocated { class, page: p.0 });
                }
            }
        }
        let mut i = 0;
        while i < pages.len() {
            let c = st.classes[class.index()].as_ref().unwrap();
            let mut j = i + 1;
            while j < pages.len() && pages[j].0 == pages[j - 1].0 + 1 && !pages[j].0.is_multiple_of(c.chunk_pages) {
                j += 1;
            }
            let at = base + i as u64 * PAGE;
            let run_len = (j - i) as u64 * PAGE;
            let chunk_no = (pages[i].0 / c.chunk_pages) as usize;
            let chunk = c.chunks[chunk_no].as_ref().expect("an allocated page lies in a created chunk");
            let in_chunk = (pages[i].0 % c.chunk_pages) as u64 * PAGE;
            // SAFETY: the caller owns the range; the descriptor is a live dma-buf of this chunk and
            // the offset and length lie inside it (the run stays inside one chunk).
            let r = unsafe {
                libc::mmap(at as *mut _, run_len as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_FIXED, chunk.fd.as_raw_fd(), in_chunk as libc::off_t)
            };
            if r == libc::MAP_FAILED {
                return Err(PoolError::Mmap { address: at, source: std::io::Error::last_os_error() });
            }
            let memory = chunk.memory;
            if in_mirror {
                st.mirror.as_mut().unwrap().note_cpu_mapping_changes(std::iter::once(at / PAGE..at / PAGE + (j - i) as u64));
            }
            st.stats.map_calls += 1;
            for (k, &page) in pages.iter().enumerate().take(j).skip(i) {
                let slot = (base / PAGE) + k as u64;
                if let Some((oc, op)) = st.table.set(slot, Some((class, page)))
                    && let Some(o) = st.classes[oc.index()].as_mut()
                {
                    // The sparse bind of the old page is replaced by the new bind below (later entries win).
                    o.remove_slot(op.0, slot);
                }
                st.classes[class.index()].as_mut().unwrap().add_slot(page.0, slot);
                if in_mirror {
                    let off = (page.0 % st.classes[class.index()].as_ref().unwrap().chunk_pages) as u64 * PAGE;
                    let m = st.mirror.as_mut().unwrap();
                    if m.opts.lazy {
                        m.note_map(slot * PAGE, Self::bind_key(class, page), memory, off);
                    } else {
                        m.bind(slot * PAGE, memory, off);
                    }
                }
                st.stats.pages_mapped += 1;
            }
            i = j;
        }
        Ok(())
    }

    /// Puts anonymous memory back over `count` slots from `address` and forgets what they showed
    /// (see [`Restore`]). Slots that show nothing are left alone. Inside the mirror it queues the
    /// unbinds. Returns how many slots were unmapped.
    ///
    /// # Safety
    /// Unless `restore` is [`Restore::Forget`], `address` to `address + count * 64 KiB` must be address
    /// space the caller owns: the call replaces the pool's mappings in it (`MAP_FIXED`).
    pub unsafe fn unmap(&self, address: *mut u8, count: u32, restore: Restore) -> Result<u32, PoolError> {
        let base = address as u64;
        if base == 0 || !base.is_multiple_of(PAGE) || (base / PAGE).saturating_add(count as u64) > SLOT_LIMIT {
            self.lock().counters.failures[batch::FAIL_BAD_ARGUMENT as usize] += 1;
            return Err(PoolError::BadAddress(base));
        }
        // SAFETY: the caller's guarantee covers the range.
        unsafe { self.lock().unmap_counted(base / PAGE, count as u64, restore) }
    }

    /// # Safety
    /// As [`Pool::unmap`].
    pub(crate) unsafe fn unmap_locked(st: &mut State, first_slot: u64, count: u64, restore: Restore) -> Result<u32, PoolError> {
        let prot = match restore {
            Restore::NoAccess | Restore::Forget => libc::PROT_NONE,
            Restore::ReadWrite => libc::PROT_READ | libc::PROT_WRITE,
        };
        let mut done = 0u32;
        let mut run_start: Option<u64> = None;
        for slot in first_slot..=first_slot + count {
            let mapped = slot < first_slot + count && st.table.get(slot).is_some();
            match (mapped, run_start) {
                (true, None) => run_start = Some(slot),
                (false, Some(s)) => {
                    if restore != Restore::Forget {
                        // SAFETY: the slots s..slot are inside the caller's range.
                        let r = unsafe {
                            libc::mmap((s * PAGE) as *mut _, ((slot - s) * PAGE) as usize, prot, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED | libc::MAP_NORESERVE, -1, 0)
                        };
                        if r == libc::MAP_FAILED {
                            return Err(PoolError::Mmap { address: s * PAGE, source: std::io::Error::last_os_error() });
                        }
                    }
                    for k in s..slot {
                        if let Some((c, p)) = st.table.set(k, None) {
                            if let Some(cd) = st.classes[c.index()].as_mut() {
                                cd.remove_slot(p.0, k);
                            }
                            if let Some(m) = st.mirror.as_mut()
                                && m.contains(k * PAGE, PAGE)
                            {
                                m.unbind(k * PAGE);
                            }
                            st.stats.pages_unmapped += 1;
                            done += 1;
                        }
                    }
                    if let Some(m) = st.mirror.as_mut() {
                        m.note_cpu_mapping_changes(std::iter::once(s..slot));
                    }
                    run_start = None;
                }
                _ => {}
            }
        }
        Ok(done)
    }

    /// Turns a title address range into pool buffer ranges through the plain chunk buffers. The
    /// contiguous answer allocates nothing.
    pub fn resolve(&self, address: u64, len: u64) -> Result<Resolved, PoolError> {
        if len == 0 {
            return Err(PoolError::EmptyRange);
        }
        let end = address.checked_add(len).ok_or(PoolError::BadAddress(address))?;
        let st = self.lock();
        let first_slot = address / PAGE;
        let last_slot = (end - 1) / PAGE;
        let mut head: Option<Segment> = None;
        let mut rest: Vec<Segment> = Vec::new();
        for slot in first_slot..=last_slot {
            let (class, page) = st.table.get(slot).ok_or(PoolError::Unmapped(slot * PAGE))?;
            let c = st.classes[class.index()].as_ref().ok_or(PoolError::NoSuchClass(class))?;
            let chunk = c.chunks[(page.0 / c.chunk_pages) as usize].as_ref().ok_or(PoolError::NotAllocated { class, page: page.0 })?;
            let slot_start = slot * PAGE;
            let from = address.max(slot_start);
            let to = end.min(slot_start + PAGE);
            let offset = (page.0 % c.chunk_pages) as u64 * PAGE + (from - slot_start);
            let seg = Segment { address: from, class, buffer: chunk.buffer, offset, len: to - from };
            let last = rest.last_mut().or(head.as_mut());
            match last {
                Some(l) if l.buffer == seg.buffer && l.offset + l.len == offset && l.address + l.len == from => l.len += seg.len,
                Some(_) => rest.push(seg),
                None => head = Some(seg),
            }
        }
        let head = head.expect("a range of at least one slot");
        Ok(if rest.is_empty() {
            Resolved::Contiguous(head)
        } else {
            let mut all = Vec::with_capacity(rest.len() + 1);
            all.push(head);
            all.append(&mut rest);
            Resolved::Scattered(all)
        })
    }

    /// The sparse buffer and the offset in it that show the title range `[address, address + len)`.
    /// The bounds are checked. In the default mode an unbound page reads as zeros and a bind that was
    /// queued but not flushed is not in effect yet. In lazy mode ([`MirrorOptions::lazy`]) the call
    /// first queues the binds the range needs, like [`Pool::ensure_bound`]; the caller still flushes
    /// and waits on the semaphore.
    pub fn gpu_view(&self, address: u64, len: u64) -> Result<(vk::Buffer, u64), PoolError> {
        let mut st = self.lock();
        let st = &mut *st;
        let m = st.mirror.as_ref().ok_or(PoolError::NoMirror)?;
        if len == 0 || !m.contains(address, len) {
            return Err(PoolError::OutsideMirror { address, len });
        }
        let (buffer, offset) = (m.buffer, address - m.base);
        if m.opts.lazy {
            Self::ensure_locked(st, address, len);
        }
        Ok((buffer, offset))
    }

    /// Queues the shared mirror's binds for this range and returns its buffer and offset. A CPU-mapped
    /// pool page takes precedence over a renderer-owned fallback page. A hole clears any old bind.
    /// The fallback is queried with a slot-aligned address under the pool lock and must refer to an
    /// allocated page in this pool, retained by the renderer through its last GPU use.
    /// This operation changes only sparse bindings. It leaves CPU mappings and their records alone.
    /// Returns `None` if the CPU mappings changed since the caller staged the fallback bytes.
    /// If a fallback is invalid, binds for earlier slots remain queued.
    pub fn gpu_view_shared(&self, address: u64, len: u64, cpu_epoch: u64, fallback: impl FnMut(u64) -> Option<(PageClass, PageIndex)>) -> Result<Option<(vk::Buffer, u64)>, PoolError> {
        let mut st = self.lock();
        if st.mirror.as_ref().ok_or(PoolError::NoMirror)?.cpu_epoch != cpu_epoch {
            return Ok(None);
        }
        Self::gpu_view_shared_locked(&mut st, address, len, fallback).map(Some)
    }

    /// Removes the renderer-owned bind for this slot if it still points at that staged page.
    /// The caller keeps the page alive until its last GPU use has retired.
    pub fn clear_staged_bind(&self, address: u64, class: PageClass, page: PageIndex) {
        let mut st = self.lock();
        let pooled = st.table.get(address / PAGE).is_some();
        if let Some(m) = st.mirror.as_mut()
            && (m.opts.lazy || !pooled)
        {
            m.unbind_if(address, Self::bind_key(class, page));
        }
    }

    fn gpu_view_shared_locked(st: &mut State, address: u64, len: u64, mut fallback: impl FnMut(u64) -> Option<(PageClass, PageIndex)>) -> Result<(vk::Buffer, u64), PoolError> {
        let m = st.mirror.as_mut().ok_or(PoolError::NoMirror)?;
        if len == 0 || !m.contains(address, len) {
            return Err(PoolError::OutsideMirror { address, len });
        }
        m.stats.shared_views += 1;
        let mut unbound = false;
        for slot in address / PAGE..=(address + len - 1) / PAGE {
            let at = slot * PAGE;
            let pooled = st.table.get(slot);
            if let Some((class, page)) = pooled.or_else(|| fallback(at)) {
                let c = st.classes[class.index()].as_ref().ok_or(PoolError::NoSuchClass(class))?;
                match c.allocated.get(page.0 as usize) {
                    None => return Err(PoolError::PageOutOfRange { class, page: page.0, pages: c.pages }),
                    Some(false) => return Err(PoolError::NotAllocated { class, page: page.0 }),
                    Some(true) => {}
                }
                let chunk = c.chunks[(page.0 / c.chunk_pages) as usize].as_ref().expect("an allocated page lies in a created chunk");
                let off = u64::from(page.0 % c.chunk_pages) * PAGE;
                let key = Self::bind_key(class, page);
                unbound |= pooled.is_some() && !m.is_bound_to(at, key);
                m.ensure(at, key, chunk.memory, off);
            } else {
                m.unbind_shared(at);
            }
        }
        m.stats.shared_unbound_at_use += u64::from(unbound);
        Ok((m.buffer, address - m.base))
    }

    /// Lazy mode: queues the binds for the pages of `[address, address + len)` that are not bound to the
    /// page the title has mapped there now, and returns how many it queued. Slots the title has not
    /// mapped are skipped (the GPU reads zeros or the old page from them). Call it for every range a
    /// draw reads, then [`Pool::flush_binds`] once for the submission. Without lazy mode it only checks
    /// the bounds and returns 0 (the binds were queued by `map`).
    pub fn ensure_bound(&self, address: u64, len: u64) -> Result<usize, PoolError> {
        let mut st = self.lock();
        let st = &mut *st;
        let m = st.mirror.as_ref().ok_or(PoolError::NoMirror)?;
        if len == 0 || !m.contains(address, len) {
            return Err(PoolError::OutsideMirror { address, len });
        }
        Ok(if m.opts.lazy { Self::ensure_locked(st, address, len) } else { 0 })
    }

    /// [`Pool::ensure_bound`] for many ranges under one lock.
    pub fn ensure_bound_ranges(&self, ranges: &[(u64, u64)]) -> Result<usize, PoolError> {
        let mut st = self.lock();
        let st = &mut *st;
        let m = st.mirror.as_ref().ok_or(PoolError::NoMirror)?;
        for &(address, len) in ranges {
            if len == 0 || !m.contains(address, len) {
                return Err(PoolError::OutsideMirror { address, len });
            }
        }
        let lazy = m.opts.lazy;
        Ok(if lazy { ranges.iter().map(|&(a, l)| Self::ensure_locked(st, a, l)).sum() } else { 0 })
    }

    fn ensure_locked(st: &mut State, address: u64, len: u64) -> usize {
        let first = address / PAGE;
        let last = (address + len - 1) / PAGE;
        let mut queued = 0;
        for slot in first..=last {
            let Some((class, page)) = st.table.get(slot) else { continue };
            let Some(c) = st.classes[class.index()].as_ref() else { continue };
            let Some(chunk) = c.chunks[(page.0 / c.chunk_pages) as usize].as_ref() else { continue };
            let off = (page.0 % c.chunk_pages) as u64 * PAGE;
            if st.mirror.as_mut().unwrap().ensure(slot * PAGE, Self::bind_key(class, page), chunk.memory, off) {
                queued += 1;
            }
        }
        queued
    }

    fn bind_key(class: PageClass, page: PageIndex) -> u64 {
        ((class.index() as u64) << 32) | u64::from(page.0)
    }

    /// Counters of the mirror's own work (zero without a mirror).
    pub fn mirror_stats(&self) -> MirrorStats {
        self.lock().mirror.as_ref().map(|m| m.stats).unwrap_or_default()
    }

    /// The first address and the length of the mirrored range, if there is a mirror.
    pub fn mirror_range(&self) -> Option<(u64, u64)> {
        self.lock().mirror.as_ref().map(|m| (m.base, m.span))
    }

    /// How many page binds are queued and not sent.
    pub fn pending_binds(&self) -> usize {
        self.lock().mirror.as_ref().map_or(0, Mirror::pending)
    }

    /// Sends the queued binds in one `vkQueueBindSparse` and returns at once. The bind signals a
    /// semaphore; the next submission that uses the mirror must wait on it ([`Pool::take_bind_wait`]).
    pub fn flush_binds(&self) -> Result<FlushInfo, PoolError> {
        self.flush(false)
    }

    /// Like [`Pool::flush_binds`], but waits until the binds have completed and leaves no semaphore.
    pub fn flush_binds_blocking(&self) -> Result<FlushInfo, PoolError> {
        self.flush(true)
    }

    fn flush(&self, blocking: bool) -> Result<FlushInfo, PoolError> {
        let _paced = self.paced.lock().unwrap_or_else(|p| p.into_inner());
        let mut st = self.lock();
        let st = &mut *st;
        let m = st.mirror.as_mut().ok_or(PoolError::NoMirror)?;
        let info = m.flush(self.gpu(), blocking)?;
        if info.binds > 0 {
            st.stats.flushes += 1;
            st.stats.binds_sent += info.binds as u64;
        }
        Ok(info)
    }

    /// Sends the queued binds `chunk` bind entries at a time, waiting for each chunk to finish and
    /// sleeping `gap` after it, so that other threads' submissions get the driver and the kernel in
    /// between. The last chunk signals the semaphore of [`Pool::take_bind_wait`] and is not waited for.
    /// Returns when the last chunk is sent.
    ///
    /// Measured (`experiments/sparse-queue`): while binds run back to back, a submission on another
    /// queue takes about 13 ms instead of 0.4 ms; with 16 binds and a 1 ms gap it takes about 1 ms.
    /// The pool's state lock is held only while one chunk is sent, so `map`, `unmap` and `resolve` of
    /// other threads go on. Ordinary flushes wait until this call has returned.
    ///
    /// // shortcut: binds queued after this call has taken its list (a remap of a slot that is in the
    /// list) are sent by the next flush, after the older bind of the same slot. What would break: none;
    /// the newer bind wins. A draw that reads a slot of the list before this call returns may see its
    /// old content.
    pub fn flush_binds_paced(&self, chunk: usize, gap: std::time::Duration) -> Result<FlushInfo, PoolError> {
        let start = std::time::Instant::now();
        let chunk = chunk.max(1);
        let _paced = self.paced.lock().unwrap_or_else(|p| p.into_inner());
        let (binds, pending) = {
            let mut st = self.lock();
            st.mirror.as_mut().ok_or(PoolError::NoMirror)?.stage()
        };
        let parts = binds.chunks(chunk).count();
        for (i, part) in binds.chunks(chunk).enumerate() {
            let last = i + 1 == parts;
            {
                let mut st = self.lock();
                let st = &mut *st;
                let m = st.mirror.as_mut().unwrap();
                m.send(self.gpu(), part, !last)?;
                m.stats.paced_chunks += 1;
            }
            if !last && !gap.is_zero() {
                std::thread::sleep(gap);
            }
        }
        if !binds.is_empty() {
            let mut st = self.lock();
            st.stats.flushes += 1;
            st.stats.binds_sent += binds.len() as u64;
        }
        Ok(FlushInfo { pending, binds: binds.len(), elapsed: start.elapsed() })
    }

    /// The semaphore that the next submission must wait on before it uses the mirror, if a flush has
    /// signalled one since the last call. Give it back with [`Pool::recycle_bind_semaphores`] after the
    /// submission has finished.
    pub fn take_bind_wait(&self) -> Option<vk::Semaphore> {
        self.lock().mirror.as_mut().and_then(Mirror::take_wait)
    }

    /// Makes the semaphores of finished submissions available again.
    pub fn recycle_bind_semaphores(&self) {
        if let Some(m) = self.lock().mirror.as_mut() {
            m.recycle();
        }
    }

    /// Flushes the binds, then records, submits and waits for one command buffer that first waits for
    /// them. The safe way to use the mirror in a test or a tool.
    pub fn submit_synced(&self, record: impl FnOnce(&ash::Device, vk::CommandBuffer)) -> Result<(), PoolError> {
        if self.mirror_range().is_some() {
            self.flush_binds()?;
        }
        let waits: Vec<vk::Semaphore> = self.take_bind_wait().into_iter().collect();
        let r = self.gpu().one_shot_waiting(&waits, record);
        if r.is_ok() {
            self.recycle_bind_semaphores();
        }
        r
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let st = self.state.get_mut().unwrap_or_else(|p| p.into_inner());
        // Put no-access memory back over every slot that still shows a pool page, so no mapping of
        // freed driver memory outlives the pool.
        let slots: Vec<u64> = st.table.mapped_slots().collect();
        for slot in slots {
            // SAFETY: these slots were mapped by this pool inside memory its caller owns.
            let _ = unsafe { Self::unmap_locked(st, slot, 1, Restore::NoAccess) };
        }
        let Some(gpu) = &self.gpu else { return };
        let dev = &gpu.device;
        // SAFETY: the GPU work that used the buffers and memory is finished once the device is idle;
        // the objects were made by this pool.
        unsafe {
            let _ = dev.device_wait_idle();
        }
        if let Some(mut m) = st.mirror.take() {
            m.destroy(gpu);
        }
        for c in st.classes.iter_mut().filter_map(Option::take) {
            for chunk in c.chunks.into_iter().flatten() {
                // SAFETY: as above.
                unsafe {
                    dev.destroy_buffer(chunk.buffer, None);
                    dev.free_memory(chunk.memory, None);
                }
                drop(chunk.fd);
            }
        }
    }
}

#[cfg(any(test, feature = "cpu-tests"))]
mod cpu_fixture {
    use super::*;

    /// A state with class S of `chunks` chunks of `cp` pages, each backed by its own memfd (no Vulkan device).
    /// Also returns a second descriptor of each memfd, for reading the bytes back.
    pub(super) fn multi_chunk_state(chunks: u32, cp: u32) -> (State, Vec<OwnedFd>) {
        use ash::vk::Handle;
        use std::os::fd::FromRawFd;
        let mut readers = Vec::new();
        let mut list = Vec::new();
        for index in 0..chunks {
            // SAFETY: plain system calls; each descriptor is owned by exactly one `OwnedFd`.
            let (fd, reader) = unsafe {
                let fd = libc::memfd_create(c"tessera-pool-span".as_ptr(), 0);
                assert!(fd >= 0);
                assert_eq!(libc::ftruncate(fd, (cp as u64 * PAGE) as libc::off_t), 0);
                let dup = libc::dup(fd);
                assert!(dup >= 0);
                (OwnedFd::from_raw_fd(fd), OwnedFd::from_raw_fd(dup))
            };
            readers.push(reader);
            list.push(Some(Chunk { buffer: vk::Buffer::null(), memory: vk::DeviceMemory::from_raw(u64::from(index) + 1), fd }));
        }
        let pages = chunks * cp;
        let c = ClassData {
            chunk_pages: cp,
            pages,
            chunks: list,
            free: FreeList::full(pages, cp),
            allocated: vec![false; pages as usize],
            mapped: vec![0; pages as usize],
            first_slot: vec![0; pages as usize],
            more_slots: HashMap::new(),
        };
        let st = State { classes: [Some(c), None], table: PageTable::new(), mirror: None, mirror_fallback: None, mirror_span: None, stats: PoolStats::default(), counters: PoolCounters::default() };
        (st, readers)
    }

}

#[cfg(feature = "cpu-tests")]
impl Pool {
    /// Memfd-backed pool for testing CPU mappings and sparse bind planning without Vulkan.
    #[doc(hidden)]
    pub fn new_cpu_test(base: u64, span: u64, pages: u32) -> Self {
        let (mut state, _) = cpu_fixture::multi_chunk_state(1, pages);
        state.mirror_span = Some((base, span));
        state.mirror = Some(Mirror::new(vk::Buffer::null(), vk::Fence::null(), base, span, !0, MirrorOptions::recommended()));
        Self { gpu: None, state: Mutex::new(state), paced: Mutex::new(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpu_fixture::multi_chunk_state;

    #[cfg(feature = "cpu-tests")]
    #[test]
    fn shared_mapping_history_tracks_only_changed_mirror_slots() {
        let mem = reserve((5 * PAGE) as usize).unwrap();
        let base = mem as u64;
        let first = base / PAGE;
        {
            let pool = Pool::new_cpu_test(base, 4 * PAGE, 2);
            let run = pool.alloc_pages(PageClass::S, 2).unwrap();
            let pages = [run.first, PageIndex(run.first.0 + 1)];
            pool.enable_shared_mirror();
            let snapshot = |since| {
                pool.with_cpu_mapping_changes(since, |epoch, changes, page_at| {
                    (epoch, changes.map(Iterator::collect::<Vec<_>>), page_at(base + PAGE))
                })
            };
            let (initial, unchanged, _) = snapshot(0);
            assert_eq!(unchanged, Some(vec![]));

            // SAFETY: the test owns all five slots, including the private alias outside the mirror.
            unsafe {
                pool.map_pages(run.class, &pages, mem.add(PAGE as usize)).unwrap();
                pool.map_pages(run.class, &pages[..1], mem.add((4 * PAGE) as usize)).unwrap();
            }
            let (mapped, changes, page) = snapshot(initial);
            assert_eq!(changes, Some(std::iter::once(first + 1..first + 3).collect()));
            assert_eq!(page, Some((run.class, pages[0])));

            // SAFETY: these slots are in the test reservation.
            unsafe {
                pool.map_batch(&[MapRequest { class: run.class, pages: vec![pages[1]], address: base + PAGE }]).unwrap();
                pool.unmap(mem.add((2 * PAGE) as usize), 1, Restore::ReadWrite).unwrap();
            }
            let (remapped, changes, page) = snapshot(mapped);
            assert_eq!(changes, Some(vec![first + 1..first + 2, first + 2..first + 3]));
            assert_eq!(page, Some((run.class, pages[1])));

            // Forget one mapped slot and two holes, then repeat the forget.
            for count in [1, 0] {
                assert_eq!(pool.forget_ranges(&[(base, 3)]).unwrap(), count);
            }
            let (forgotten, changes, page) = snapshot(remapped);
            assert_eq!(changes, Some(std::iter::once(first + 1..first + 2).collect()));
            assert_eq!(page, None);
            assert_eq!(snapshot(forgotten).1, Some(vec![]));
        }
        // SAFETY: the pool is dropped and the test still owns the whole reservation.
        assert_eq!(unsafe { libc::munmap(mem.cast(), (5 * PAGE) as usize) }, 0);
    }

    #[cfg(feature = "cpu-tests")]
    #[test]
    fn shared_mapping_history_reports_overflow_and_keeps_recent_changes() {
        let pool = Pool::new_cpu_test(PAGE, 2 * PAGE, 2);
        pool.enable_shared_mirror();
        let (initial, latest) = {
            let mut state = pool.lock();
            let mirror = state.mirror.as_mut().unwrap();
            let initial = mirror.cpu_epoch;
            // A batch may overflow partway through a single epoch.
            mirror.note_cpu_mapping_changes(std::iter::repeat_n(1..2, mirror::CPU_MAPPING_HISTORY + 1));
            let latest = mirror.cpu_epoch;
            mirror.note_cpu_mapping_changes(std::iter::once(2..3));
            (initial, latest)
        };
        pool.with_cpu_mapping_changes(initial, |_, changes, _| assert!(changes.is_none()));
        pool.with_cpu_mapping_changes(latest, |epoch, changes, _| {
            assert_eq!(epoch, latest + 1);
            assert!(changes.unwrap().eq(std::iter::once(2..3)));
        });
    }

    #[test]
    fn slot_bookkeeping() {
        let mut c = ClassData {
            chunk_pages: 8,
            pages: 8,
            chunks: vec![None],
            free: FreeList::empty(8),
            allocated: vec![true; 8],
            mapped: vec![0; 8],
            first_slot: vec![0; 8],
            more_slots: HashMap::new(),
        };
        c.add_slot(3, 10);
        c.add_slot(3, 20);
        c.add_slot(3, 30);
        assert_eq!((c.mapped[3], c.first_slot[3]), (3, 10));
        c.remove_slot(3, 20);
        c.remove_slot(3, 10);
        assert_eq!((c.mapped[3], c.first_slot[3]), (1, 30));
        c.remove_slot(3, 30);
        assert_eq!((c.mapped[3], c.first_slot[3], c.more_slots.len()), (0, 0, 0));
    }

    #[test]
    fn shared_bind_plan_reads_both_backings_and_preserves_cpu_mappings() {
        use ash::vk::Handle;
        use std::os::unix::fs::FileExt;

        let (mut st, readers) = multi_chunk_state(2, 2);
        let readers: Vec<std::fs::File> = readers.into_iter().map(Into::into).collect();
        let pages = st.classes[PageClass::S.index()].as_mut().unwrap();
        pages.take_run(0, 4);
        let title = reserve(2 * PAGE as usize).unwrap();
        let private = reserve(PAGE as usize).unwrap();
        let base = title as u64;
        st.mirror_span = Some((base, 2 * PAGE));
        st.mirror = Some(Mirror::new(vk::Buffer::null(), vk::Fence::null(), base, 2 * PAGE, !0, MirrorOptions::recommended()));
        let pool = Pool { gpu: None, state: Mutex::new(st), paced: Mutex::new(()) };
        pool.enable_shared_mirror();
        // SAFETY: the test owns both reservations. Only the first title slot is overlaid.
        unsafe {
            assert_eq!(libc::mprotect(title.cast(), (2 * PAGE) as usize, libc::PROT_READ | libc::PROT_WRITE), 0);
            title.add(PAGE as usize).write(0xaa);
            pool.map_pages(PageClass::S, &[PageIndex(1)], title).unwrap();
            title.add(PAGE as usize - 1).write(0x19);
            pool.map_pages(PageClass::S, &[PageIndex(3)], private).unwrap();
            private.write(0x37);
        }
        let epoch = pool.with_cpu_mappings(|epoch, _| epoch);
        let fallback = |at| (at == base + PAGE).then_some((PageClass::S, PageIndex(3)));
        assert_eq!(pool.gpu_view_shared(base + PAGE - 1, 2, epoch, fallback).unwrap().unwrap().1, PAGE - 1);
        assert_eq!(pool.page_at(base), Some((PageClass::S, PageIndex(1))));
        assert_eq!(pool.page_at(base + PAGE), None);
        assert_eq!(pool.page_at(private as u64), Some((PageClass::S, PageIndex(3))));
        assert_eq!(pool.with_cpu_mappings(|current, _| current), epoch);
        // SAFETY: the second title slot is still the original read-write mapping.
        assert_eq!(unsafe { title.add(PAGE as usize).read() }, 0xaa);

        let (binds, _) = pool.lock().mirror.as_mut().unwrap().stage();
        assert_eq!(binds.len(), 2);
        let mut crossing = [0; 2];
        for (i, bind) in binds.iter().enumerate() {
            assert_eq!((bind.resource_offset, bind.size, bind.memory_offset), (i as u64 * PAGE, PAGE, PAGE));
            let chunk = bind.memory.as_raw() as usize - 1;
            let byte_offset = if i == 0 { PAGE - 1 } else { 0 };
            readers[chunk].read_exact_at(&mut crossing[i..i + 1], bind.memory_offset + byte_offset).unwrap();
        }
        assert_eq!(crossing, [0x19, 0x37]);

        // Crossing the same boundary with a hole must clear the old fallback binding.
        pool.gpu_view_shared(base + PAGE - 1, 2, epoch, |_| None).unwrap().unwrap();
        let (binds, _) = pool.lock().mirror.as_mut().unwrap().stage();
        assert_eq!(binds.len(), 1);
        assert_eq!(binds[0].resource_offset, PAGE);
        assert!(binds[0].memory.is_null());
        assert_eq!(unsafe { title.add(PAGE as usize).read() }, 0xaa);

        // The bridge forgets its overlay, and the shared mirror clears that bind as well.
        pool.forget_ranges(&[(base, 1)]).unwrap();
        assert!(pool.gpu_view_shared(base, PAGE, epoch, |_| panic!("an old epoch must not use fallback")).unwrap().is_none());
        let (binds, _) = pool.lock().mirror.as_mut().unwrap().stage();
        assert_eq!(binds.len(), 1);
        assert_eq!(binds[0].resource_offset, 0);
        assert!(binds[0].memory.is_null());
        drop(pool);
        // SAFETY: both ranges are the original test reservations.
        unsafe {
            release(title, 2 * PAGE as usize).unwrap();
            release(private, PAGE as usize).unwrap();
        }
    }

    #[test]
    fn a_run_across_chunk_boundaries_is_mapped_and_freed_per_page() {
        let (mut st, readers) = multi_chunk_state(3, 4);
        let cp = 4u32;
        let c = st.classes[0].as_mut().unwrap();
        // Take pages 0..2 first so the next run starts at 2 and crosses the boundaries at 4 and 8.
        let head = c.free.find(2, false).unwrap();
        c.take_run(head, 2);
        let first = c.free.find(8, false).unwrap();
        assert_eq!(first, 2, "the run starts in chunk 0 and ends in chunk 2");
        c.take_run(first, 8);
        assert_eq!(c.free.find(8, false), Err(2));
        let pages: Vec<PageIndex> = (first..first + 8).map(PageIndex).collect();
        let area = reserve(8 * PAGE as usize).unwrap() as u64;
        // SAFETY: the test owns the reserved area.
        unsafe { Pool::map_pages_in(&mut st, PageClass::S, &pages, area as *mut u8).unwrap() };
        // Pages 2..4 (chunk 0), 4..8 (chunk 1), 8..10 (chunk 2): three mmaps.
        assert_eq!(st.stats.map_calls, 3);
        for k in 0..8u64 {
            // SAFETY: the 8 slots are mapped read-write.
            unsafe { ((area + k * PAGE) as *mut u64).write(0x1000 + k) };
        }
        for k in 0..8u32 {
            let page = first + k;
            let (chunk, in_chunk) = (page / cp, (page % cp) as u64 * PAGE);
            let mut got = [0u8; 8];
            // SAFETY: the descriptor is a live memfd of that chunk and the offset lies inside it.
            let n = unsafe { libc::pread(readers[chunk as usize].as_raw_fd(), got.as_mut_ptr().cast(), 8, in_chunk as libc::off_t) };
            assert_eq!(n, 8);
            assert_eq!(u64::from_ne_bytes(got), 0x1000 + k as u64, "page {page} reads back through chunk {chunk}");
            assert_eq!(st.table.get(area / PAGE + k as u64), Some((PageClass::S, PageIndex(page))));
        }
        // The run cannot be freed while it is mapped; a refusal changes nothing.
        let c = st.classes[0].as_mut().unwrap();
        assert!(matches!(c.release_run(PageClass::S, first, 8), Err(PoolError::StillMapped { page: 2, .. })));
        assert_eq!(c.free.find(8, false), Err(2));
        // Unmap the four slots of chunk 1: that part can be freed, the rest cannot yet.
        // SAFETY: the slots lie inside the test's area.
        let n = unsafe { Pool::unmap_locked(&mut st, area / PAGE + 2, 4, Restore::NoAccess).unwrap() };
        assert_eq!(n, 4);
        let c = st.classes[0].as_mut().unwrap();
        c.release_run(PageClass::S, 4, 4).unwrap();
        assert_eq!(c.free.runs(), vec![(4, 4), (10, 2)]);
        // SAFETY: as above.
        unsafe { Pool::unmap_locked(&mut st, area / PAGE, 8, Restore::NoAccess).unwrap() };
        let c = st.classes[0].as_mut().unwrap();
        c.release_run(PageClass::S, 2, 2).unwrap();
        c.release_run(PageClass::S, 8, 2).unwrap();
        assert_eq!(c.free.runs(), vec![(2, 10)], "the pieces of chunks 0, 1 and 2 merge into one run");
        c.release_run(PageClass::S, 0, 2).unwrap();
        assert_eq!(c.free.runs(), vec![(0, 12)]);
        assert_eq!(c.free.find(12, false), Ok(0));
        assert_eq!(c.free.find(5, true), Err(4));
        // SAFETY: the area came from `reserve`.
        unsafe { release(area as *mut u8, 8 * PAGE as usize).unwrap() };
    }
}
