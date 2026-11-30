//! The argument blocks of the Wine unix-library entries (architecture section 6.2).
//!
//! The Windows side calls an entry through `__wine_unix_call_dispatcher(handle, code, args)`; `args`
//! points to one block from this module. Both sides run in one address space, so a block may hold
//! addresses as `u64`. Every field has a fixed width and every block is a multiple of 8 bytes with
//! 8-byte alignment.
//!
//! An entry returns a status as its return value: 0 is success, anything else is one of [`status`].
//! Blocks with an output say so in their field docs.

/// The version of the blocks in this module. `init` refuses a caller that was built for another.
///
/// Version 2: `PoolCreateArgs` gained the chunk size and the sparse mirror fields at its end; entries
/// `POOL_SELFTEST` and `POOL_PROTECT` were added; `UNMAP_FORGET` was added.
///
/// Version 3: the live link. Entries `LIVE_INIT`, `LIVE_SUBMIT`, `LIVE_WAIT` and `LIVE_PRESENTED` were added
/// (`docs/research/21-live-link.md`); `SHUTDOWN` also stops the live renderer. Nothing of version 2 changed
/// in layout.
///
/// Version 4 (shared title memory, step A, `docs/research/32-pool-abi.md`): entries `POOL_MAP_BATCH`, `POOL_FORGET_RANGES`
/// and `POOL_STATS` were added; `PoolCreateArgs::flags` gained [`CREATE_SHARED_RENDERER_DEVICE`] and [`CREATE_SURFACE`];
/// `LiveInitArgs::flags` gained [`LIVE_USE_POOL`]; status [`status::ROLLBACK_FAILED`] was added. No block of version 3
/// changed in layout.
pub const ABI_VERSION: u32 = 4;

/// Entry numbers, in the order of the `__wine_unix_call_funcs` table.
pub mod entry {
    /// [`super::InitArgs`].
    pub const INIT: u32 = 0;
    /// [`super::PoolCreateArgs`].
    pub const POOL_CREATE: u32 = 1;
    /// [`super::PoolMapArgs`].
    pub const POOL_MAP: u32 = 2;
    /// [`super::PoolUnmapArgs`].
    pub const POOL_UNMAP: u32 = 3;
    /// [`super::SubmitBatchArgs`].
    pub const SUBMIT_BATCH: u32 = 4;
    /// [`super::ShutdownArgs`].
    pub const SHUTDOWN: u32 = 5;
    /// [`super::PoolAllocArgs`]. Not in the first list of entries; added because the pool must hand
    /// out page numbers and only the Linux side holds the free list.
    pub const POOL_ALLOC: u32 = 6;
    /// [`super::PoolFreeArgs`].
    pub const POOL_FREE: u32 = 7;
    /// [`super::SelfTestArgs`]: a GPU copy through the sparse mirror, for tests running inside Wine.
    pub const POOL_SELFTEST: u32 = 8;
    /// [`super::ProtectArgs`]: `mprotect` on pool pages from the Linux side.
    pub const POOL_PROTECT: u32 = 9;
    /// [`super::LiveInitArgs`] (since version 3): makes the device and the live renderer.
    pub const LIVE_INIT: u32 = 10;
    /// [`super::LiveSubmitArgs`] (since version 3): one queue operation with its definitions and recordings.
    pub const LIVE_SUBMIT: u32 = 11;
    /// [`super::LiveWaitArgs`] (since version 3): completions and counters, optionally waiting.
    pub const LIVE_WAIT: u32 = 12;
    /// [`super::LivePresentedArgs`] (since version 3): the last presented image kept, as RGBA8.
    pub const LIVE_PRESENTED: u32 = 13;
    /// [`super::LiveTargetArgs`] (added after version 3 without a version change, `docs/research/27-one-window.md`):
    /// says where the live renderer shows its pictures. May be called when the title's window exists and again when it
    /// is made anew.
    pub const LIVE_TARGET: u32 = 14;
    /// [`super::PoolMapBatchArgs`] (since version 4): many page runs mapped at title addresses, all or nothing.
    pub const POOL_MAP_BATCH: u32 = 15;
    /// [`super::PoolForgetRangesArgs`] (since version 4): the `UNMAP_FORGET` form for a list of ranges.
    pub const POOL_FORGET_RANGES: u32 = 16;
    /// [`super::PoolStatsArgs`] (since version 4): counters of the pool.
    pub const POOL_STATS: u32 = 17;
    /// How many entries the table has.
    pub const COUNT: usize = 18;
}

/// Return values of the entries.
pub mod status {
    /// The call worked.
    pub const OK: u32 = 0;
    /// `init` was called with a different [`super::ABI_VERSION`].
    pub const BAD_ABI: u32 = 1;
    /// An entry other than `init` was called before `init`.
    pub const NOT_INITIALISED: u32 = 2;
    /// No usable Vulkan device was found.
    pub const NO_VULKAN: u32 = 3;
    /// `pool_create` was called twice, or a pool entry before it.
    pub const POOL_STATE: u32 = 4;
    /// An argument was out of range or misaligned.
    pub const BAD_ARGUMENT: u32 = 5;
    /// The pool has no run of pages that long, or the class does not exist.
    pub const OUT_OF_PAGES: u32 = 6;
    /// The operating system refused a mapping.
    pub const MAP_FAILED: u32 = 7;
    /// The record batch is damaged.
    pub const BAD_RECORDS: u32 = 8;
    /// Any other failure; the library logs the details to its standard error.
    pub const FAILED: u32 = 9;
    /// The live renderer lost its device or stopped after a failure (since version 3). The process is about to end, or
    /// the live renderer was stopped on purpose; every later live entry answers this.
    pub const DEVICE_LOST: u32 = 10;
    /// A live entry was called before `LIVE_INIT` succeeded (since version 3).
    pub const NOT_LIVE: u32 = 11;
    /// A `POOL_MAP_BATCH` failed on a mapping and the library could not put every slot back as it was (since version 4).
    /// The pool's tables are consistent with the address space, but some slots of the batch show anonymous memory.
    pub const ROLLBACK_FAILED: u32 = 12;
}

/// Reason codes of a failed pool batch entry (`reason` fields of [`PoolMapBatchArgs`] and [`PoolForgetRangesArgs`], and the
/// index into [`PoolStatsArgs::failures`]).
pub mod fail {
    /// No failure.
    pub const NONE: u32 = 0;
    /// A misaligned, null, empty or out-of-slot-range argument, a reserved field that is not 0, or an unknown flag.
    pub const BAD_ARGUMENT: u32 = 1;
    /// The class does not exist (unknown value, or left out when the pool was created).
    pub const NO_CLASS: u32 = 2;
    /// A page index is beyond its class.
    pub const PAGE_RANGE: u32 = 3;
    /// A page is not allocated.
    pub const NOT_ALLOCATED: u32 = 4;
    /// A run lies partly or wholly outside the mirrored range.
    pub const OUTSIDE_MIRROR: u32 = 5;
    /// `mmap` failed.
    pub const MMAP: u32 = 6;
    /// Any other reason.
    pub const OTHER: u32 = 7;
    /// How many reason codes there are.
    pub const COUNT: usize = 8;
}

/// Values of the `state` fields of the live blocks.
pub mod live_state {
    /// The renderer works.
    pub const RUNNING: u32 = 0;
    /// The device was lost.
    pub const LOST: u32 = 1;
    /// The renderer stopped after an error that is not a device loss.
    pub const FAILED: u32 = 2;
    /// `SHUTDOWN` was called.
    pub const STOPPED: u32 = 3;
}

/// Flag for [`PoolUnmapArgs::flags`]: put read-write anonymous memory back instead of no-access
/// memory. Use it when the area is committed memory owned by Wine.
pub const UNMAP_RESTORE_READ_WRITE: u32 = 1;

/// Flag for [`PoolUnmapArgs::flags`]: forget the pages and queue the sparse unbinds, but do not touch the
/// address space. For ranges that Wine has already taken back (after `VirtualFree`), where mapping
/// anonymous memory over them would overwrite whatever Wine put there since.
pub const UNMAP_FORGET: u32 = 2;

/// Flag for [`PoolCreateArgs::flags`]: create the sparse mirror without residency (cheaper binds; every
/// page the GPU touches must then be bound).
pub const CREATE_NO_RESIDENCY: u32 = 1;

/// Flag for [`PoolCreateArgs::flags`] (since version 4): make the pool on the renderer's own device (all its features) with
/// `MirrorOptions::recommended()`, and keep it in the library's state so that `LIVE_INIT` with [`LIVE_USE_POOL`] uses the
/// same pool and device. Without the flag the pool gets a device of its own and eager binds, as before.
pub const CREATE_SHARED_RENDERER_DEVICE: u32 = 2;

/// Flag for [`PoolCreateArgs::flags`], together with [`CREATE_SHARED_RENDERER_DEVICE`] (since version 4): the device is made
/// with the surface and swapchain extensions, as `LIVE_WINDOW` needs.
pub const CREATE_SURFACE: u32 = 4;

/// `init`: checks the version and prepares the library. Nothing is created on the GPU yet.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct InitArgs {
    /// In: the caller's [`ABI_VERSION`].
    pub abi_version: u32,
    /// In: flags. None are defined.
    pub flags: u32,
    /// Out: the library's [`ABI_VERSION`].
    pub library_abi_version: u32,
    /// Out: the Linux process id, so the caller can tell the library runs in its own process.
    pub pid: u32,
}

/// `pool_create`: creates the Vulkan device and one allocation per class.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct PoolCreateArgs {
    /// In: bytes of class S (0 for none). Rounded up to whole pages.
    pub s_bytes: u64,
    /// In: bytes of class V (0 for none). Rounded up to whole pages.
    pub v_bytes: u64,
    /// Out: pages in class S.
    pub s_pages: u32,
    /// Out: pages in class V.
    pub v_pages: u32,
    /// In (since version 2): bytes of one chunk; 0 means 4 GiB minus 64 KiB.
    pub chunk_bytes: u64,
    /// In (since version 2): first address of the range the sparse mirror covers, 64 KiB aligned, inside
    /// address space the caller owns. Unused when `mirror_span` is 0.
    pub mirror_base: u64,
    /// In (since version 2): bytes of that range; 0 creates no mirror.
    pub mirror_span: u64,
    /// In (since version 2): see [`CREATE_NO_RESIDENCY`].
    pub flags: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
}

/// `pool_alloc`: takes a run of contiguous pages from a class.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct PoolAllocArgs {
    /// In: the class (0 = S, 1 = V).
    pub class: u32,
    /// In: how many pages.
    pub count: u32,
    /// Out: the index of the first page.
    pub first_page: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
}

/// `pool_free`: returns a run of pages. Fails if any of them is still mapped.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct PoolFreeArgs {
    /// In: the class.
    pub class: u32,
    /// In: the index of the first page.
    pub first_page: u32,
    /// In: how many pages.
    pub count: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
}

/// `pool_map`: maps `count` pages at consecutive 64 KiB slots starting at `address`. The page for slot
/// `i` is `pages[i]` when `pages` is not 0, else `first_page + i`.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct PoolMapArgs {
    /// In: the address of the first slot. 64 KiB aligned, inside address space the caller owns.
    pub address: u64,
    /// In: the address of an array of `count` page indexes (`u32` each), or 0.
    pub pages: u64,
    /// In: the class.
    pub class: u32,
    /// In: how many pages.
    pub count: u32,
    /// In: the first page when `pages` is 0.
    pub first_page: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
}

/// `pool_unmap`: puts anonymous memory back over `count` slots from `address`.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct PoolUnmapArgs {
    /// In: the address of the first slot.
    pub address: u64,
    /// In: how many slots.
    pub count: u32,
    /// In: flags; see [`UNMAP_RESTORE_READ_WRITE`].
    pub flags: u32,
}

/// Most entries of one [`PoolMapBatchArgs`] or ranges of one [`PoolForgetRangesArgs`].
pub const BATCH_MAX: u32 = 1 << 16;

/// One run of a `pool_map_batch`: `count` pages of `class` mapped at consecutive 64 KiB slots from `address`. The page for
/// slot `i` is `pages[i]` when `pages` is not 0, else `first_page + i`. Same layout and meaning as [`PoolMapArgs`].
///
/// Layout (offset, bytes): `address` 0 (8), `pages` 8 (8), `class` 16 (4), `count` 20 (4), `first_page` 24 (4), `reserved` 28 (4);
/// 32 bytes.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct MapBatchEntry {
    /// In: title address of the first slot. 64 KiB aligned.
    pub address: u64,
    /// In: address of an array of `count` page indexes (`u32` each, 4-byte aligned), or 0.
    pub pages: u64,
    /// In: the class (0 = S, 1 = V).
    pub class: u32,
    /// In: how many pages (at least 1).
    pub count: u32,
    /// In: the first page when `pages` is 0.
    pub first_page: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
}

/// `pool_map_batch` (since version 4): applies `count` [`MapBatchEntry`] in order, all or nothing.
///
/// Semantics. Every entry is checked before the first mapping: aligned non-null address, slots below 2^31, `count` at least 1,
/// class exists, every page index inside its class and allocated, the whole run inside the mirrored range (a pool with a
/// mirror) or entirely outside it. Any failure answers the matching status, sets `failed_entry` and `reason` and changes
/// nothing (no mapping, no table entry, no bind, no epoch change). Then the entries are applied in order with
/// `MAP_FIXED`; where two entries cover one slot the later wins, and one page may appear any number of times (aliases).
/// If an `mmap` fails (for example `vm.max_map_count`), every slot the batch changed is put back: slots that showed a pool page
/// are mapped to it again; slots that showed nothing of the pool get anonymous read-write memory (// shortcut: the bytes the
/// caller had there were replaced by the first mapping and cannot come back). That answers [`status::MAP_FAILED`], or
/// [`status::ROLLBACK_FAILED`] if a restoring `mmap` failed too. The caller owns the address space of every entry
/// (the contract of [`PoolMapArgs`]).
///
/// Thread-safety: takes the library's global lock (serialised with every other pool entry) and the pool's state lock; the
/// epoch rises under the state lock. Unit: addresses are title addresses, `count` is in 64 KiB pages.
///
/// Layout (offset, bytes): `entries` 0 (8), `count` 8 (4), `flags` 12 (4), `pages_mapped` 16 (8), `failed_entry` 24 (4),
/// `reason` 28 (4), `epoch` 32 (8), `elapsed_ns` 40 (8); 48 bytes.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct PoolMapBatchArgs {
    /// In: address of an array of `count` [`MapBatchEntry`] (8-byte aligned).
    pub entries: u64,
    /// In: number of entries, 1 to [`BATCH_MAX`].
    pub count: u32,
    /// In: flags. None are defined.
    pub flags: u32,
    /// Out: pages mapped (the sum of the entries' counts on success, 0 on failure).
    pub pages_mapped: u64,
    /// Out: on failure the index of the entry at fault, else `u32::MAX`.
    pub failed_entry: u32,
    /// Out: a [`fail`] code.
    pub reason: u32,
    /// Out: the pool epoch after the call (rises by one on a success, unchanged on a failure).
    pub epoch: u64,
    /// Out: nanoseconds spent inside the pool for this call.
    pub elapsed_ns: u64,
}

/// One range of a `pool_forget_ranges`: `count` slots from `address`. Layout: `address` 0 (8), `count` 8 (4), `reserved` 12 (4);
/// 16 bytes.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct ForgetRange {
    /// In: title address of the first slot, 64 KiB aligned.
    pub address: u64,
    /// In: number of 64 KiB slots (at least 1).
    pub count: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
}

/// `pool_forget_ranges` (since version 4): [`UNMAP_FORGET`] for a list of ranges. Slots that show a pool page are forgotten (the
/// pool's tables and the queued sparse unbinds); slots that show nothing are skipped; the address space is NOT touched. All
/// ranges are checked first (aligned non-null address, `count` at least 1, slots below 2^31); on failure nothing changes.
/// Cannot fail after that. Thread-safety and units as [`PoolMapBatchArgs`]. The epoch rises by one when at least one slot was
/// forgotten.
///
/// Layout (offset, bytes): `ranges` 0 (8), `count` 8 (4), `flags` 12 (4), `slots_forgotten` 16 (8), `failed_range` 24 (4),
/// `reason` 28 (4), `epoch` 32 (8), `elapsed_ns` 40 (8); 48 bytes.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct PoolForgetRangesArgs {
    /// In: address of an array of `count` [`ForgetRange`] (8-byte aligned).
    pub ranges: u64,
    /// In: number of ranges, 1 to [`BATCH_MAX`].
    pub count: u32,
    /// In: flags. None are defined.
    pub flags: u32,
    /// Out: slots that showed a pool page and were forgotten.
    pub slots_forgotten: u64,
    /// Out: on failure the index of the range at fault, else `u32::MAX`.
    pub failed_range: u32,
    /// Out: a [`fail`] code.
    pub reason: u32,
    /// Out: the pool epoch after the call.
    pub epoch: u64,
    /// Out: nanoseconds spent inside the pool for this call.
    pub elapsed_ns: u64,
}

/// `pool_stats` (since version 4): a snapshot of the pool's counters (all since pool creation). Needs a pool
/// ([`status::POOL_STATE`] otherwise). Thread-safety: as the other pool entries. `flags` and `reserved` must be 0.
///
/// Layout: `flags` 0 (4), `reserved` 4 (4), then 25 `u64` at offsets 8, 16, ... in the order of the fields; 208 bytes.
/// "Map" fields count the batch entry and the single `pool_map` entry alike unless the name says batch.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct PoolStatsArgs {
    /// In: flags. None are defined.
    pub flags: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
    /// Out: the pool epoch: rises by one for every call that changed at least one slot (map, batch, unmap, forget).
    pub epoch: u64,
    /// Out: `pool_map_batch` calls that succeeded.
    pub map_batch_calls: u64,
    /// Out: entries applied by them.
    pub map_batch_entries: u64,
    /// Out: pages mapped, by any entry (a page mapped twice counts twice).
    pub pages_mapped: u64,
    /// Out: `mmap` calls made to map pages (neighbouring pages share one).
    pub mmap_calls: u64,
    /// Out: slots unmapped or forgotten.
    pub pages_unmapped: u64,
    /// Out: `pool_forget_ranges` calls that succeeded plus `pool_unmap` calls with [`UNMAP_FORGET`].
    pub forget_calls: u64,
    /// Out: slots forgotten by `pool_forget_ranges`.
    pub slots_forgotten: u64,
    /// Out: nanoseconds spent inside map calls (`pool_map` and `pool_map_batch`, failed ones too).
    pub map_ns: u64,
    /// Out: nanoseconds spent inside forget calls.
    pub forget_ns: u64,
    /// Out: bytes of class S memory made (chunks created, system memory shared with the process).
    pub shmem_bytes: u64,
    /// Out: bytes of class V memory made (chunks created).
    pub vram_bytes: u64,
    /// Out: pages of class S now allocated.
    pub pages_allocated_s: u64,
    /// Out: pages of class V now allocated.
    pub pages_allocated_v: u64,
    /// Out: 64 KiB slots that show a pool page now.
    pub mapped_slots: u64,
    /// Out: sparse bind entries sent.
    pub binds_sent: u64,
    /// Out: flushes that sent binds.
    pub flushes: u64,
    /// Out: calls that failed, by [`fail`] code (index 0 is always 0).
    pub failures: [u64; fail::COUNT],
}

/// `submit_batch`: hands the renderer a buffer of call records (see [`crate::record`]).
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct SubmitBatchArgs {
    /// In: the address of the first record word.
    pub records: u64,
    /// In: the number of 8-byte words.
    pub words: u64,
    /// Out: the number of records read.
    pub records_read: u64,
}

/// `shutdown`: frees everything `pool_create` made.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct ShutdownArgs {
    /// Reserved, must be 0.
    pub reserved: u64,
}

/// `pool_selftest`: flushes the pending sparse binds, then lets the GPU copy `len` bytes at the title
/// address `address` through the sparse mirror. Mode 0 copies the range out to a host buffer and returns
/// the checksum of what the GPU saw. Mode 1 fills the range from a host buffer holding a pattern made
/// from `seed` and returns the checksum of the pattern; the caller then reads the range through its own
/// mapping and compares. The checksum is FNV-1a over the range read as little-endian `u64` words:
/// `h = 0xcbf29ce484222325; for each word w: h = (h ^ w) * 0x100000001b3`.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct SelfTestArgs {
    /// In: first address (64 KiB aligned) inside the mirrored range.
    pub address: u64,
    /// In: length in bytes, a multiple of 8, at most 256 MiB.
    pub len: u64,
    /// In: seed of the pattern (mode 1).
    pub seed: u64,
    /// In: 0 = read the range, 1 = write the range.
    pub mode: u32,
    /// In: flags. None are defined.
    pub flags: u32,
    /// Out: the checksum.
    pub checksum: u64,
    /// Out: microseconds spent flushing the sparse binds (a blocking flush).
    pub flush_us: u64,
    /// Out: microseconds from submitting the copy to its completion.
    pub gpu_us: u64,
    /// Out: sparse binds that the flush sent.
    pub binds: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
}

/// Mode of [`ProtectArgs`]: alternate `PROT_NONE` and read-write `iterations` times, end read-write.
pub const PROTECT_ALTERNATE: u32 = 0;
/// Mode of [`ProtectArgs`]: set read-write once.
pub const PROTECT_READ_WRITE: u32 = 1;
/// Mode of [`ProtectArgs`]: set no access once.
pub const PROTECT_NONE: u32 = 2;

/// `pool_protect`: calls `mprotect` from the Linux side on a range of pool pages, `iterations` times in
/// [`PROTECT_ALTERNATE`] mode (measuring the loop), once in the other modes.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct ProtectArgs {
    /// In: first address, 4 KiB aligned.
    pub address: u64,
    /// In: length in bytes.
    pub len: u64,
    /// In: how many `mprotect` calls (mode 0).
    pub iterations: u32,
    /// In: one of the `PROTECT_*` modes.
    pub mode: u32,
    /// Out: nanoseconds the calls took in all.
    pub total_ns: u64,
    /// Out: calls that failed.
    pub failures: u32,
    /// Out: `errno` of the last failure.
    pub last_errno: u32,
}

/// Bytes of [`LiveInitArgs::device_name`].
pub const LIVE_DEVICE_NAME_BYTES: usize = 64;

/// Flag for [`LiveInitArgs::flags`]: `LIVE_SUBMIT` returns when the batch is queued instead of when its commands
/// have been translated and submitted to the GPU. The title may then change memory that the batch still has to
/// read (the copy stage reads title memory at translation time). For measuring only.
pub const LIVE_ASYNC_STAGE: u32 = 1;

/// Flag for [`LiveInitArgs::flags`]: draws wait for their pipelines instead of being skipped (a first picture
/// with no missing draws, at the price of a slow first frame).
pub const LIVE_BLOCK_PIPELINES: u32 = 2;

/// Flag for [`LiveInitArgs::flags`]: the renderer opens a native window and shows the presented pictures in it (the
/// instance is made with the surface extensions; with no display the renderer goes on without a window). The unix
/// side's environment `TESSERA_WINDOW=0` turns it off again.
pub const LIVE_WINDOW: u32 = 4;

/// Flag for [`LiveInitArgs::flags`], together with [`LIVE_WINDOW`]: the instance gets the surface extensions but no window
/// is opened until `LIVE_TARGET` says where the pictures go (the title's own window, or a window of ours). Pictures made
/// before that are not shown.
pub const LIVE_WINDOW_DEFERRED: u32 = 8;

/// Flag for [`LiveInitArgs::flags`] (since version 4): use the pool and device that `POOL_CREATE` made with
/// [`CREATE_SHARED_RENDERER_DEVICE`] instead of making new ones. Answers [`status::POOL_STATE`] when there is no such pool.
/// `pool_bytes` is then ignored and the window flags only choose what the presenter does (the device was made by
/// `POOL_CREATE`, see [`CREATE_SURFACE`]). // shortcut: the renderer then reads the pool's mirror at title addresses and does
/// no copy stage, which is step B of `docs/research/31`; not run on the card.
pub const LIVE_USE_POOL: u32 = 16;

/// Values of [`LiveTargetArgs::mode`].
pub mod target_mode {
    /// Show nothing in a window any more (the window is released).
    pub const OFF: u32 = 0;
    /// Show the pictures on the X11 drawable [`super::LiveTargetArgs::drawable`] of the title's own window.
    pub const WINE_X11_DRAWABLE: u32 = 1;
    /// Open a window of our own (a native Wayland toplevel titled "tessera").
    pub const OWN_WINDOW: u32 = 2;
}

/// Where the live pictures go, as the user asks for it (`TESSERA_WINDOW`, launcher option `WINDOW=`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMode {
    /// In the title's own window; a window of our own when its X11 drawable cannot be had.
    Title,
    /// In a window of our own beside the title's.
    Own,
    /// In no window.
    Off,
}

impl WindowMode {
    /// Parses the value of `TESSERA_WINDOW`: `title`, `own`, `off`; the older `1` means `own` and `0` means `off`. `None`
    /// for anything else; no value at all (the caller's `None`) is `Title`.
    pub fn parse(text: Option<&str>) -> Option<WindowMode> {
        let t = text.unwrap_or("").trim();
        let is = |w: &str| t.eq_ignore_ascii_case(w);
        if t.is_empty() || is("title") {
            Some(WindowMode::Title)
        } else if is("own") || t == "1" {
            Some(WindowMode::Own)
        } else if is("off") || t == "0" {
            Some(WindowMode::Off)
        } else {
            None
        }
    }

    /// The `LIVE_INIT` flags this mode needs.
    pub const fn live_flags(self) -> u32 {
        match self {
            WindowMode::Title => LIVE_WINDOW | LIVE_WINDOW_DEFERRED,
            WindowMode::Own => LIVE_WINDOW,
            WindowMode::Off => 0,
        }
    }
}

/// `live_target`: where the live renderer shows its pictures from now on. A target replaces the one before it (its window
/// is released first). With [`target_mode::WINE_X11_DRAWABLE`] the renderer makes its own X connection and a Vulkan
/// surface on `drawable`; when that fails the entry answers [`status::FAILED`], the reason is in `message`, and the renderer
/// shows nothing until the next target.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct LiveTargetArgs {
    /// In: one of the [`target_mode`] values.
    pub mode: u32,
    /// In: flags. None are defined.
    pub flags: u32,
    /// In: the X11 window id (`WINE_X11_DRAWABLE`).
    pub drawable: u64,
    /// Out: the width of the window's swapchain in pixels, 0 when there is none.
    pub width: u32,
    /// Out: the height of the window's swapchain in pixels, 0 when there is none.
    pub height: u32,
    /// Out: what happened, NUL terminated (the reason on a failure).
    pub message: [u8; LIVE_MESSAGE_BYTES],
}

/// Bytes of [`LiveTargetArgs::message`].
pub const LIVE_MESSAGE_BYTES: usize = 192;

impl Default for LiveTargetArgs {
    fn default() -> Self {
        LiveTargetArgs { mode: 0, flags: 0, drawable: 0, width: 0, height: 0, message: [0; LIVE_MESSAGE_BYTES] }
    }
}

/// `live_init`: makes the Vulkan device, the renderer and its thread. The title's memory is read by address
/// from this process (the copy stage); nothing is mapped at title addresses.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct LiveInitArgs {
    /// In: first address of the title range the renderer may read, 64 KiB aligned.
    pub title_base: u64,
    /// In: bytes of that range.
    pub title_span: u64,
    /// In: bytes of pool memory for copies of title pages (0: 4.5 GiB).
    pub pool_bytes: u64,
    /// In: address of a NUL-terminated directory for shader caches and picture files, or 0 for `TESSERA_DATA_DIR`.
    pub data_dir: u64,
    /// In: slots of the largest shader-visible view heap the title will create (0: 1,245,184, the largest heap of
    /// the recorded trace). A larger heap is refused with a named error.
    pub view_heap_slots: u32,
    /// In: pipeline build threads (0: 4).
    pub pipeline_threads: u32,
    /// In: `LIVE_*` flags.
    pub flags: u32,
    /// In: a picture file for every this many presents (0: `TESSERA_LIVE_PRESENT_EVERY`, else 30).
    pub present_every: u32,
    /// In: batches that may wait for the renderer before `live_submit` blocks (0: 8).
    pub queue_depth: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
    /// Out: the device name, NUL terminated.
    pub device_name: [u8; LIVE_DEVICE_NAME_BYTES],
}

impl Default for LiveInitArgs {
    fn default() -> Self {
        LiveInitArgs { title_base: 0, title_span: 0, pool_bytes: 0, data_dir: 0, view_heap_slots: 0, pipeline_threads: 0, flags: 0, present_every: 0, queue_depth: 0, reserved: 0, device_name: [0; LIVE_DEVICE_NAME_BYTES] }
    }
}

/// One recording of a [`LiveSubmitArgs`] batch: the records of a closed command list.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct LiveRecording {
    /// The recording's tag, the number the `Execute` record of the batch names it by.
    pub tag: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
    /// Address of the first record word (8-byte aligned).
    pub words: u64,
    /// Number of 8-byte words.
    pub count: u64,
}

/// `live_submit`: one queue operation as the shim's `Backend::submit` sees it: the definitions made since the last
/// batch, the recordings the operation runs, and the operation's own records (`Execute`, `Signal`, `Wait`,
/// `Present`, `CopyPageMappings`). The library copies everything before it returns or before it starts the GPU
/// work (see `LIVE_ASYNC_STAGE`); the caller may reuse the memory when the entry returns.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct LiveSubmitArgs {
    /// In: address of the definition record words (object, view and pipeline creation, releases), or 0.
    pub definitions: u64,
    /// In: number of 8-byte words.
    pub definitions_words: u64,
    /// In: address of an array of `recording_count` [`LiveRecording`], or 0.
    pub recordings: u64,
    /// In: number of recordings.
    pub recording_count: u32,
    /// In: flags. None are defined.
    pub flags: u32,
    /// In: address of the queue record words, or 0.
    pub queue: u64,
    /// In: number of 8-byte words.
    pub queue_words: u64,
    /// Out: the batch's serial number, counted from 1. Completion of serial `n` means every batch up to `n` has run.
    pub serial: u64,
    /// Out: a `live_state` value.
    pub state: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
}

/// Flag for [`LiveWaitArgs::flags`]: do not wait, only report.
pub const LIVE_WAIT_POLL: u32 = 1;

/// `live_wait`: reports what has completed, optionally after waiting until more has. The shim's pump thread calls it in
/// a loop with the `completed` it last saw and signals the fences of batches up to the new `completed`.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct LiveWaitArgs {
    /// In: wait until `completed` is above this (or the timeout passes, or the state changes).
    pub after: u64,
    /// In: milliseconds to wait at most.
    pub timeout_ms: u32,
    /// In: `LIVE_WAIT_*` flags.
    pub flags: u32,
    /// Out: batches whose work has finished on the GPU (or was refused).
    pub completed: u64,
    /// Out: batches handed in.
    pub submitted: u64,
    /// Out: `Execute` records run.
    pub executes: u64,
    /// Out: `Present` records seen.
    pub presents: u64,
    /// Out: draws and dispatches that reached the GPU.
    pub issued: u64,
    /// Out: draws and dispatches dropped for any reason.
    pub dropped: u64,
    /// Out: of them, skipped because their pipeline was not built yet.
    pub unready: u64,
    /// Out: draws refused by the preflight (a hang-capable input).
    pub refused: u64,
    /// Out: title pages copied by the copy stage so far.
    pub pages_copied: u64,
    /// Out: a `live_state` value.
    pub state: u32,
    /// Reserved, must be 0.
    pub reserved: u32,
}

/// `live_presented`: copies the last kept presented image (RGBA8, top row first) into the caller's buffer.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct LivePresentedArgs {
    /// In: address of the buffer, or 0 to only learn the size.
    pub buffer: u64,
    /// In: bytes the buffer holds.
    pub capacity: u64,
    /// Out: bytes the image needs (width times height times 4); 0 when no image was kept yet.
    pub bytes: u64,
    /// Out: the number of the present the image belongs to, counted from 1.
    pub present_number: u64,
    /// Out: width in pixels.
    pub width: u32,
    /// Out: height in pixels.
    pub height: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    macro_rules! check {
        ($t:ty, $size:expr) => {
            assert_eq!(size_of::<$t>(), $size, stringify!($t));
            assert_eq!(size_of::<$t>() % 8, 0, stringify!($t));
            assert!(align_of::<$t>() <= 8, stringify!($t));
        };
    }

    #[test]
    fn blocks() {
        check!(InitArgs, 16);
        check!(PoolCreateArgs, 56);
        check!(PoolAllocArgs, 16);
        check!(PoolFreeArgs, 16);
        check!(PoolMapArgs, 32);
        check!(PoolUnmapArgs, 16);
        check!(SubmitBatchArgs, 24);
        check!(ShutdownArgs, 8);
        check!(SelfTestArgs, 64);
        check!(ProtectArgs, 40);
        check!(LiveInitArgs, 120);
        check!(LiveRecording, 24);
        check!(LiveSubmitArgs, 64);
        check!(LiveWaitArgs, 96);
        check!(LivePresentedArgs, 40);
        check!(LiveTargetArgs, 216);
        check!(MapBatchEntry, 32);
        check!(PoolMapBatchArgs, 48);
        check!(ForgetRange, 16);
        check!(PoolForgetRangesArgs, 48);
        check!(PoolStatsArgs, 208);
        assert_eq!(std::mem::offset_of!(PoolMapBatchArgs, failed_entry), 24);
        assert_eq!(std::mem::offset_of!(PoolMapBatchArgs, epoch), 32);
        assert_eq!(std::mem::offset_of!(PoolForgetRangesArgs, epoch), 32);
        assert_eq!(std::mem::offset_of!(PoolStatsArgs, failures), 8 + 17 * 8);
        assert_eq!(entry::COUNT, 18);
        assert_eq!(entry::POOL_STATS as usize, entry::COUNT - 1);
        assert_eq!(ABI_VERSION, 4);
    }

    #[test]
    fn window_modes_parse() {
        assert_eq!(WindowMode::parse(None), Some(WindowMode::Title));
        assert_eq!(WindowMode::parse(Some("title")), Some(WindowMode::Title));
        assert_eq!(WindowMode::parse(Some(" OWN ")), Some(WindowMode::Own));
        assert_eq!(WindowMode::parse(Some("1")), Some(WindowMode::Own));
        assert_eq!(WindowMode::parse(Some("off")), Some(WindowMode::Off));
        assert_eq!(WindowMode::parse(Some("0")), Some(WindowMode::Off));
        assert_eq!(WindowMode::parse(Some("both")), None);
        assert_eq!(WindowMode::Title.live_flags(), LIVE_WINDOW | LIVE_WINDOW_DEFERRED);
        assert_eq!(WindowMode::Off.live_flags(), 0);
    }
}
