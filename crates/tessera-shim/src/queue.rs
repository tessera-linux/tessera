use crate::diag::invalid;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Condvar;

use crate::ledger::{Cat, LockId, Tracked, scope};

use tessera_proto::any::AnyCall;
use tessera_proto::calls::Call;
use tessera_proto::create::{CreateFence, CreateQueue};
use tessera_proto::object::ObjectKind;
use tessera_proto::pack::{Items, Words32};
use tessera_proto::record::{Opcode, RecordReader};
use tessera_proto::queue::{
    CopyPageMappings, Execute, PageRangeEntry, Plane, PlaneParams, Present, PresentPlanes, Signal,
    Wait,
};

use crate::backend::{BackendError, Records};
use crate::diag;
use crate::object::*;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct QueueDesc {
    kind: u32,
    priority: i32,
    flags: u32,
    nodes: u32,
}

#[repr(C)]
struct Queue {
    header: ObjectHeader,
    kind: u32,
    desc: QueueDesc,
}

const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

pub(crate) extern "system" fn create(
    this: This,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    crate::diag::note(DEVICE, 0x40 / 8);
    let Some(desc) = read(desc) else {
        return invalid!();
    };
    make(this, desc, 0, 0, false, iid, out)
}

pub(crate) extern "system" fn create_x(
    this: This,
    desc: *const [u32; 4],
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    crate::diag::note(DEVICE, 0x180 / 8);
    let Some([kind, flags, pipe, queue]) = read(desc) else {
        return invalid!();
    };
    make(
        this,
        QueueDesc {
            kind,
            priority: 0,
            flags,
            nodes: 1,
        },
        pipe,
        queue,
        true,
        iid,
        out,
    )
}

fn make(
    this: This,
    desc: QueueDesc,
    pipe: u32,
    queue: u32,
    extended: bool,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    if let Err(hr) = validate(QUEUE, iid, out) {
        return hr;
    }
    let Some(id) = next_id(ObjectKind::Queue) else {
        return E_OUTOFMEMORY;
    };
    let table = if context(this).newer {
        &NEW_TABLE
    } else {
        &OLD_TABLE
    };
    let object = Queue {
        header: ObjectHeader::new(table),
        kind: desc.kind,
        desc,
    };
    publish(
        allocate(this, QUEUE, id, object),
        out,
        &CreateQueue {
            kind: desc.kind,
            priority: desc.priority as u32,
            flags: desc.flags,
            nodes: desc.nodes,
            pipe,
            queue,
            extended: u32::from(extended),
        },
    )
}

fn backend_result(result: Result<(), BackendError>) -> HRESULT {
    match result {
        Ok(()) => S_OK,
        Err(BackendError::NotConnected) => E_NOTIMPL,
        Err(BackendError::InvalidRecords | BackendError::RecordTooLarge) => invalid!(),
        // The native renderer is gone (it logged that once); the title runs on without a picture and its fences complete.
        Err(BackendError::DeviceLost) => S_OK,
    }
}

/// A queue record to the backend; the serial the backend gave when the work completes later.
fn event_serial<'a>(this: This, call: &impl Call<'a>) -> Result<Option<u64>, HRESULT> {
    let mut words = Records::default();
    if words.push(id(this), call).is_err() {
        return Err(invalid!());
    }
    match context(this).submit(&[], words.as_slice()) {
        Ok(serial) => Ok(serial),
        Err(e) => match backend_result(Err(e)) {
            S_OK => Ok(None),
            hr => Err(hr),
        },
    }
}

fn event<'a>(this: This, call: &impl Call<'a>) -> HRESULT {
    event_serial(this, call).err().unwrap_or(S_OK)
}

fn execute_lists(
    this: This,
    count: u32,
    lists: *const This,
    token: u64,
    flags: u32,
) -> Result<(), BackendError> {
    let mut recordings = Vec::with_capacity(count as usize);
    for &list in slice(lists, count as usize) {
        recordings.push(crate::list::recording(list).ok_or(BackendError::InvalidRecords)?);
    }
    if recordings.len() != count as usize {
        return Err(BackendError::InvalidRecords);
    }
    let tags: Vec<u32> = recordings.iter().map(|r| r.tag).collect();
    let context = context(this);
    let mut words = Records::default();
    words.push(
        id(this),
        &Execute {
            timestamp: context.timestamp(),
            token,
            flags,
            recordings: Words32::Typed(&tags),
        },
    )?;
    let serial = match context.submit(&recordings, words.as_slice()) {
        Ok(serial) => serial,
        // Lost: the writes are applied at once so that nothing the title waits on stays unset.
        Err(BackendError::DeviceLost) => {
            for recording in &recordings {
                apply_bottom_writes(context, recording.words);
            }
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    match serial {
        Some(serial) => {
            // The batch finishes later: its writes are kept (the words are borrowed only for this call) and stored when it has.
            let writes: Vec<BottomWrite> = recordings.iter().flat_map(|r| bottom_writes(r.words, 0, 0)).collect();
            if !writes.is_empty() {
                context.register(serial, crate::completion::Item::Writes(writes));
            }
        }
        None if context.backend.completes_immediately() => {
            // The work has "run": what it stores at the bottom of the pipe is in memory now.
            for recording in &recordings {
                apply_bottom_writes(context, recording.words);
            }
        }
        None => {}
    }
    Ok(())
}

extern "system" fn execute(this: This, count: u32, lists: *const This) {
    execute_with(this, count, lists, 0, 0, 0x50 / 8);
}

extern "system" fn execute_x(this: This, count: u32, lists: *const This, token: u64, flags: u32) {
    execute_with(this, count, lists, token, flags, 0x118 / 8);
}

fn execute_with(this: This, count: u32, lists: *const This, token: u64, flags: u32, slot: usize) {
    let _timed = scope(Cat::Execute);
    diag::note(QUEUE, slot);
    diag::EXECUTES.fetch_add(1, Ordering::Relaxed);
    if crate::watch_probe::enabled() {
        crate::watch_probe::ask_per_execute();
    }
    if let Err(error) = execute_lists(this, count, lists, token, flags) {
        crate::log::shim_log!("ID3D12CommandQueue::ExecuteCommandLists: {error}");
    }
}

/// One bottom-of-pipe write found in a recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BottomWrite {
    pub address: u64,
    pub value: u64,
    pub bytes: usize,
    /// 0 a plain value, 1 the GPU timestamp, 2 the system timestamp: `value` holds what the caller of [`bottom_writes`] gave
    /// for these, and [`BottomWrite::resolved`] puts the ticks of the moment in.
    pub timestamp: u8,
}

impl BottomWrite {
    /// The value to store, with timestamps taken from `gpu_ticks` and `system_ticks`.
    pub(crate) fn resolved(&self, gpu_ticks: u64, system_ticks: u64) -> u64 {
        match self.timestamp {
            1 => gpu_ticks,
            2 => system_ticks,
            _ => self.value,
        }
    }
}

/// The bottom-of-pipe value writes of a recording, in order. Flag 1 of the 64-bit form stores the
/// GPU timestamp (`gpu_ticks`), flag 2 the system timestamp (`system_ticks`); the 32-bit form
/// ignores flags.
pub(crate) fn bottom_writes(
    words: &[u64],
    gpu_ticks: u64,
    system_ticks: u64,
) -> impl Iterator<Item = BottomWrite> + '_ {
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    RecordReader::new(words).filter_map(move |record| {
        let record = record.ok()?;
        match record.opcode {
            Opcode::Write32BitValueBottomOfPipeX | Opcode::Write64BitValueBottomOfPipeX => {}
            _ => return None,
        }
        match AnyCall::decode(record.opcode, record.args)? {
            AnyCall::Write32BitValueBottomOfPipeX(c) => Some(BottomWrite {
                address: c.address,
                value: u64::from(c.value),
                bytes: 4,
                timestamp: 0,
            }),
            AnyCall::Write64BitValueBottomOfPipeX(c) => Some(BottomWrite {
                address: c.address,
                value: match c.flags {
                    GPU_TIMESTAMP => gpu_ticks,
                    SYSTEM_TIMESTAMP => system_ticks,
                    _ => c.value,
                },
                bytes: 8,
                timestamp: match c.flags {
                    GPU_TIMESTAMP => 1,
                    SYSTEM_TIMESTAMP => 2,
                    _ => 0,
                },
            }),
            _ => None,
        }
    })
}

/// Stores `bytes` (4 or 8) of `value` at `address` in this process. False when the address is not
/// writable (the call fails instead of faulting).
#[cfg(windows)]
fn store(address: u64, value: u64, bytes: usize) -> bool {
    let stored = {
        let _timed = scope(Cat::Stores);
        crate::bottom_store::write(address, value, bytes)
    };
    if stored {
        // Outside the timed scope: a wake is not a store.
        after_store(address, bytes, set_event);
    }
    stored
}

#[cfg(not(windows))]
fn store(_: u64, _: u64, _: usize) -> bool {
    // shortcut: no safe way to probe an address here; the Linux build only runs tests, which use
    // `apply_with` and a sink of their own.
    false
}

fn system_ticks() -> u64 {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryPerformanceCounter(count: *mut i64) -> i32;
        }
        let mut count = 0;
        // SAFETY: a valid out pointer.
        unsafe { QueryPerformanceCounter(&mut count) };
        count as u64
    }
    #[cfg(not(windows))]
    0
}

fn writes_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_SHIM_NO_BOP_WRITES").is_none_or(|v| v != "1"))
}

/// Applies a recording's bottom-of-pipe writes through `sink`; returns how many failed.
pub(crate) fn apply_with(
    words: &[u64],
    gpu_ticks: u64,
    system_ticks: u64,
    mut sink: impl FnMut(u64, u64, usize) -> bool,
) -> u64 {
    let mut failed = 0;
    for w in bottom_writes(words, gpu_ticks, system_ticks) {
        if w.address == 0 || !sink(w.address, w.value, w.bytes) {
            failed += 1;
        }
    }
    failed
}

/// Applies what a finished batch was waiting to do.
pub(crate) fn apply_item(context: &crate::backend::Context, item: crate::completion::Item) {
    match item {
        crate::completion::Item::Fence { fence, value } => {
            set_fence(fence.0, value);
            drop(fence);
        }
        crate::completion::Item::Writes(writes) => {
            if !writes_enabled() {
                return;
            }
            let gpu = (context.timestamp() / 10).max(1);
            let sys = system_ticks();
            let failed = writes.iter().filter(|w| w.address == 0 || !store(w.address, w.resolved(gpu, sys), w.bytes)).count() as u64;
            note_write_failures(failed);
        }
    }
}

fn note_write_failures(failed: u64) {
    if failed != 0 {
        let before = diag::WRITE_FAILURES.fetch_add(failed, Ordering::Relaxed);
        if before == 0 {
            crate::log::shim_log!(
                "tessera-shim: {failed} bottom-of-pipe write(s) hit unwritable memory (counted, not repeated)"
            );
        }
    }
}

fn apply_bottom_writes(context: &crate::backend::Context, words: &[u64]) {
    if !writes_enabled() {
        return;
    }
    // 100 MHz ticks, never zero.
    let gpu = (context.timestamp() / 10).max(1);
    note_write_failures(apply_with(words, gpu, system_ticks(), store));
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PlanePrefix {
    token: u64,
    count: u32,
    resources: *const This,
}

/// One source view rectangle of a retail plane, in pixels of its resource: `(left, top, right, bottom)`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// The destination placement base of a retail plane: `(left, top, right, bottom)` in the display's
/// view units. A null base means full coverage of the display.
#[repr(C)]
#[derive(Clone, Copy)]
struct ViewRect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

/// The retail `PresentX` plane: [`PlanePrefix`] plus the parameters the console's display shows it
/// with (the 72-byte layout). `src_rects` points at the source view
/// rectangles, `dest` at the placement base; null means the whole resource and full coverage. The
/// shim skips extended overlay descriptions. Older callers pass only the prefix.
#[repr(C)]
#[derive(Clone, Copy)]
struct RetailPlane {
    prefix: PlanePrefix,
    src_rects: *const Rect,
    dest: *const ViewRect,
    color_space: u32,
    scale_filter: u32,
    extended_count: u32,
    _padding: u32,
    extended: *const std::ffi::c_void,
    flags: u32,
}
const _: () = assert!(size_of::<RetailPlane>() == 72);

/// Whether the retail plane parameters are recorded (`TESSERA_PRESENT_PLANE_PARAMS=0` restores the
/// older prefix-only `Present` record).
fn plane_params_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_PRESENT_PLANE_PARAMS").is_none_or(|v| v != "0"))
}

/// The parameters of one plane as the record keeps them: the prefix `prefix`, and the retail tail
/// `tail` when the caller used the 72-byte layout. Rectangles the title did not pass (a null array
/// or base) mean the whole resource and full display coverage.
fn plane_params(prefix: Plane, tail: Option<RetailPlane>) -> PlaneParams {
    let Some(t) = tail else { return PlaneParams::from_prefix(prefix) };
    // shortcut: the first source rectangle of the array, matching the first resource the record
    // keeps. A plane with several resources needs a richer replay record.
    let src = prefix.resource_count > 0 && !t.src_rects.is_null();
    let (src_rect, src_full) = if src {
        match read(t.src_rects) {
            Some(r) => ([r.left, r.top, r.right, r.bottom], 0),
            None => ([0; 4], 1),
        }
    } else {
        ([0; 4], 1)
    };
    let (dest, dest_full) = match read(t.dest) {
        Some(r) => ([r.left, r.top, r.right, r.bottom], 0),
        None => ([0.0; 4], 1),
    };
    PlaneParams {
        token: prefix.token,
        resource: prefix.resource,
        resource_count: prefix.resource_count,
        src: src_rect,
        src_full,
        dest,
        dest_full,
        color_space: t.color_space,
        scale_filter: t.scale_filter,
        flags: t.flags,
    }
}

extern "system" fn present(
    this: This,
    count: u32,
    planes: *const PlanePrefix,
    reserved: *const c_void,
) -> HRESULT {
    let hr = {
        let _timed = scope(Cat::Present);
        present_inner(this, count, planes, reserved)
    };
    // After the scope has ended, so that this Present's own time is in the frame it ends.
    if hr == S_OK {
        crate::ledger::present();
    }
    hr
}

fn present_inner(this: This, count: u32, planes: *const PlanePrefix, _: *const c_void) -> HRESULT {
    diag::note(QUEUE, 0x100 / 8);
    if count != 0 && planes.is_null() {
        return invalid!();
    }
    let context = context(this);
    let stride = if context.newer {
        72
    } else {
        size_of::<PlanePrefix>()
    };
    let mut params = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        // SAFETY: the caller provided the plane array in its device generation's ABI.
        let p = unsafe {
            planes
                .cast::<u8>()
                .add(i * stride)
                .cast::<PlanePrefix>()
                .read_unaligned()
        };
        let first = if p.count > 0 {
            read(p.resources).unwrap_or_default()
        } else {
            std::ptr::null()
        };
        // shortcut: the first resource per plane. A plane with several resources needs a richer replay record.
        let prefix = Plane { token: p.token, resource: id(first), resource_count: p.count };
        // The parameter tail exists only in the 72-byte retail layout.
        // SAFETY: the retail plane begins with the prefix read above; `stride` is its size.
        let tail = if context.newer {
            Some(unsafe { planes.cast::<u8>().add(i * stride).cast::<RetailPlane>().read_unaligned() })
        } else {
            None
        };
        params.push(plane_params(prefix, tail));
    }
    let hr = if plane_params_enabled() {
        event(
            this,
            &PresentPlanes { timestamp: context.timestamp(), planes: Items::Typed(&params) },
        )
    } else {
        // The older record: the prefix of each plane only.
        let plain: Vec<Plane> = params.iter().map(|p| p.prefix()).collect();
        event(this, &Present { timestamp: context.timestamp(), planes: Items::Typed(&plain) })
    };
    // A Present the backend took counts as a frame; the counter line and the stall guard read it.
    if hr == S_OK {
        // Where the pictures show is the backend's business; the title's window is looked at from here.
        context.backend.present_tick();
        diag::presented(&|| {
            let c = context;
            let backend = c.backend.status_line();
            format!("{} {}; {backend}", crate::diag::memory_figures(), c.memory_line())
        });
    }
    hr
}

#[repr(C)]
struct PageRange {
    kind: u32,
    start: u32,
    count: u32,
}

#[repr(C)]
struct PageBatch {
    destination: u64,
    count: u32,
    ranges: *const PageRange,
}

extern "system" fn copy_page_mappings(
    this: This,
    count: u32,
    batches: *const PageBatch,
    pool: u64,
    pool_pages: u32,
    flags: u32,
) -> HRESULT {
    let _timed = scope(Cat::PageMappings);
    diag::note(QUEUE, 0xf8 / 8);
    diag::note_unaligned("page mapping pool", pool);
    let batches = slice(batches, count as usize);
    if batches.len() != count as usize {
        return invalid!();
    }
    let mut ranges = Vec::new();
    for batch in batches {
        let source = slice(batch.ranges, batch.count as usize);
        if source.len() != batch.count as usize {
            return invalid!();
        }
        let mut address = batch.destination;
        diag::note_unaligned("page mapping destination", address);
        for r in source {
            match r.kind {
                0 if r
                    .start
                    .checked_add(r.count)
                    .is_some_and(|end| end <= pool_pages) => {}
                1 if r.start < pool_pages => {}
                2 | 3 => {}
                _ => return invalid!(),
            }
            ranges.push(PageRangeEntry {
                address,
                kind: r.kind,
                start: r.start,
                count: r.count,
            });
            let Some(end) = address.checked_add(u64::from(r.count) << 16) else {
                return invalid!();
            };
            address = end;
        }
    }
    let hr = event(
        this,
        &CopyPageMappings {
            timestamp: context(this).timestamp(),
            pool,
            pool_pages,
            flags,
            ranges: Items::Typed(&ranges),
        },
    );
    if hr == S_OK && !map_pages(&ranges, pool) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            crate::log::shim_log!("tessera-shim: a page mapping failed (pool 0x{pool:x}), not repeated");
        });
    }
    hr
}

/// Page size of the page-mapping calls.
const PAGE: u64 = 64 << 10;

/// The `(to, from, len)` mappings a run list asks for, in order: kind 0 maps pool pages from `start`
/// on, kind 1 maps pool page `start` once per page, kind 2 unmaps (`from` 0), kind 3 leaves them.
pub(crate) fn mappings(ranges: &[PageRangeEntry], pool: u64) -> Vec<(u64, u64, u64)> {
    let mut out = Vec::new();
    for r in ranges {
        let source = pool + u64::from(r.start) * PAGE;
        match r.kind {
            0 => out.push((r.address, source, u64::from(r.count) * PAGE)),
            1 => out.extend((0..u64::from(r.count)).map(|k| (r.address + k * PAGE, source, PAGE))),
            2 => out.push((r.address, 0, u64::from(r.count) * PAGE)),
            _ => {}
        }
    }
    out
}

/// Hands the mappings to the host's mapper. With none set the call is only recorded.
fn map_pages(ranges: &[PageRangeEntry], pool: u64) -> bool {
    let many = crate::hooks::many_page_mapper();
    let one = crate::hooks::page_mapper();
    if many.is_none() && one.is_none() {
        return true;
    }
    let list = mappings(ranges, pool);
    match (many, one) {
        (Some(many), _) => many(&list),
        (None, Some(one)) => list.iter().fold(true, |ok, &(to, from, len)| one(to, from, len) & ok),
        (None, None) => true,
    }
}

extern "system" fn signal(this: This, fence: This, value: u64) -> HRESULT {
    let _timed = scope(Cat::Signal);
    diag::note(QUEUE, 0x80 / 8);
    if fence.is_null() {
        return invalid!();
    }
    diag::SIGNALS.fetch_add(1, Ordering::Relaxed);
    let context = context(this);
    let call = Signal {
        timestamp: context.timestamp(),
        fence: id(fence),
        value,
    };
    let hr = match event_serial(this, &call) {
        Ok(Some(serial)) => {
            // The value is reached when the batch that carries the Signal has finished; the fence is kept until then.
            context.register(serial, crate::completion::Item::Fence { fence: Retained::new(fence), value });
            S_OK
        }
        Ok(None) => {
            if context.backend.completes_immediately() {
                // The backend runs everything at submission, so the value is reached when Signal returns.
                set_fence(fence, value);
            }
            S_OK
        }
        Err(hr) => hr,
    };
    diag::signalled(fence_address(fence), value);
    hr
}

extern "system" fn signal_x(
    this: This,
    fence: This,
    value: u64,
    _: *const c_void,
    _: *const c_void,
) -> HRESULT {
    // shortcut: the typed Signal has no sync-setting payload. Queue ordering that uses those settings needs a richer record.
    signal(this, fence, value)
}

extern "system" fn wait(this: This, fence: This, value: u64) -> HRESULT {
    let _timed = scope(Cat::QueueWait);
    diag::note(QUEUE, 0x88 / 8);
    if fence.is_null() {
        return invalid!();
    }
    // shortcut: the null backend records waits without holding later work. Real queue ordering belongs to the connected backend.
    event(
        this,
        &Wait {
            timestamp: context(this).timestamp(),
            fence: id(fence),
            value,
        },
    )
}

extern "system" fn description(this: This, out: *mut QueueDesc) {
    write(out, abi::<Queue>(this).desc);
}

extern "system" fn frequency(_: This, out: *mut u64) -> HRESULT {
    diag::note(QUEUE, 0x90 / 8);
    if out.is_null() {
        return E_POINTER;
    }
    write(out, 100_000_000);
    S_OK
}

extern "system" fn marker<const SLOT: usize, const OLD: bool>(
    _: This,
    _: u32,
    _: *const c_void,
    _: u32,
) {
    missing::<QUEUE, SLOT, OLD>();
}

extern "system" fn end_event<const OLD: bool>(_: This) {
    missing::<QUEUE, 13, OLD>();
}

const fn queue_table(newer: bool) -> Table {
    let mut t = table(QUEUE, !newer);
    install!(t; 0x50 => execute);
    if newer {
        install!(t;
            0x58 => marker::<11, false>, 0x60 => marker::<12, false>, 0x68 => end_event::<false>,
            0x80 => signal, 0x88 => wait, 0x90 => frequency, 0xe0 => description,
            0xf8 => copy_page_mappings, 0x100 => present, 0x110 => signal_x, 0x118 => execute_x,
        );
    } else {
        install!(t;
            0x58 => marker::<11, true>, 0x60 => marker::<12, true>, 0x68 => end_event::<true>,
            0x70 => signal, 0x78 => wait, 0x80 => frequency, 0xd0 => description,
            0xe8 => copy_page_mappings, 0xf0 => present, 0x100 => signal_x, 0x108 => execute_x,
        );
    }
    t
}

static OLD_TABLE: Table = queue_table(false);
static NEW_TABLE: Table = queue_table(true);

#[repr(C)]
struct Fence {
    header: ObjectHeader,
    value: AtomicU64,
    flags: u32,
    waiters: Tracked<Vec<(u64, usize)>>,
    changed: Condvar,
    /// Threads inside `block_until` now.
    blocked: AtomicU32,
}

const _: () = assert!(std::mem::offset_of!(Fence, value) == 0x10);

impl Drop for Fence {
    fn drop(&mut self) {
        crate::fence_registry::remove((&raw const self.value) as u64);
    }
}

pub(crate) extern "system" fn create_fence(
    this: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    crate::diag::note(DEVICE, 0x120 / 8);
    if let Err(hr) = validate(FENCE, iid, out) {
        return hr;
    }
    let Some(id) = next_id(ObjectKind::Fence) else {
        return E_OUTOFMEMORY;
    };
    let fence = Fence {
        header: ObjectHeader::new(&FENCE_TABLE),
        value: AtomicU64::new(initial),
        flags,
        waiters: Tracked::with_default(LockId::Fence),
        changed: Condvar::new(),
        blocked: AtomicU32::new(0),
    };
    let fence = allocate(this, FENCE, id, fence);
    crate::fence_registry::insert(fence_address(fence), fence as usize);
    publish(
        fence,
        out,
        &CreateFence {
            initial,
            flags,
            address: fence_address(fence),
        },
    )
}

impl Fence {
    /// Moves the value and wakes the events whose value is reached; `wake` sets one and says
    /// whether it did. An event that could not be set stays armed.
    fn advance(&self, value: u64, mut wake: impl FnMut(usize) -> bool) {
        let mut waiters = self.waiters.lock();
        self.value.store(value, Ordering::Release);
        self.changed.notify_all();
        waiters.retain(|&(wanted, handle)| wanted > value || !wake(handle));
    }

    /// `SetEventOnCompletion` with an event: sets it now when the value is reached, else arms it.
    fn arm(&self, wanted: u64, handle: usize, mut wake: impl FnMut(usize) -> bool) -> Armed {
        let mut waiters = self.waiters.lock();
        if self.value.load(Ordering::Acquire) < wanted {
            waiters.push((wanted, handle));
            Armed::Waiting
        } else if wake(handle) {
            Armed::Set
        } else {
            Armed::Failed
        }
    }

    /// `SetEventOnCompletion` without an event: blocks until the value is reached.
    fn block_until(&self, wanted: u64) {
        let mut waiters = self.waiters.lock();
        if self.value.load(Ordering::Acquire) < wanted {
            crate::log::shim_log!(
                "tessera-shim: a thread blocks for fence value {wanted} (now {})",
                self.value.load(Ordering::Relaxed)
            );
        }
        self.blocked.fetch_add(1, Ordering::Relaxed);
        while self.value.load(Ordering::Acquire) < wanted {
            waiters = self.changed.wait(waiters).unwrap_or_else(|e| e.into_inner());
        }
        self.blocked.fetch_sub(1, Ordering::Relaxed);
    }

    /// After a raw store into the value (the memory already holds what was stored): wakes what the value now reaches, without
    /// writing the value again. Takes the waiters lock, so a thread that checked the value under that lock and is about to wait
    /// cannot miss this. Returns `(events set, threads that were blocked)`.
    ///
    /// The value is not moved: the title wrote what it wrote (a smaller value than before stays smaller, as in memory on the
    /// hardware), and events armed for values at or below the memory's value are set.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn wake_after_store(&self, mut wake: impl FnMut(usize) -> bool) -> (usize, u32) {
        let mut waiters = self.waiters.lock();
        let value = self.value.load(Ordering::Acquire);
        let blocked = self.blocked.load(Ordering::Relaxed);
        self.changed.notify_all();
        let before = waiters.len();
        waiters.retain(|&(wanted, handle)| wanted > value || !wake(handle));
        (before - waiters.len(), blocked)
    }
}

// The Linux build has no real store (`store` is a stub there), so these are used only by its tests.
#[cfg_attr(not(windows), allow(dead_code))]
fn fence_store_wake_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("TESSERA_FENCE_STORE_WAKE").is_ok_and(|v| v.trim() == "0"))
}

/// A bottom-of-pipe store of `bytes` at `address` has been made. When it falls in a fence's value it is counted and (unless
/// `TESSERA_FENCE_STORE_WAKE=0`) the fence's armed events and blocked threads are woken, as a `Signal` would have done.
/// `wake` sets one event and says whether it did.
#[cfg_attr(not(windows), allow(dead_code))]
fn after_store(address: u64, bytes: usize, mut wake: impl FnMut(usize) -> bool) {
    crate::fence_registry::with_fence(address, bytes, |fence, value_address| {
        let n = diag::FENCE_STORES.fetch_add(1, Ordering::Relaxed) + 1;
        if !fence_store_wake_enabled() {
            if n == 1 {
                crate::log::shim_log!("tessera-shim: first bottom-of-pipe store into a fence value: fence value at {value_address:#x}, {bytes} bytes (waking is off)");
            }
            return;
        }
        let fence = abi::<Fence>(fence as This);
        let (set, blocked) = fence.wake_after_store(&mut wake);
        if set != 0 || blocked != 0 {
            diag::FENCE_STORES_WAKING.fetch_add(1, Ordering::Relaxed);
            diag::FENCE_STORE_EVENTS_SET.fetch_add(set as u64, Ordering::Relaxed);
            diag::FENCE_STORE_BLOCKED_NOTIFIED.fetch_add(u64::from(blocked), Ordering::Relaxed);
        }
        if n == 1 || (set + blocked as usize != 0 && diag::FENCE_STORES_WAKING.load(Ordering::Relaxed) <= 5) {
            crate::log::shim_log!(
                "tessera-shim: bottom-of-pipe store no. {n} into a fence value: fence value at {value_address:#x}, {bytes} bytes, memory now holds {}; woke {set} armed event(s), {blocked} blocked thread(s)",
                fence.value.load(Ordering::Relaxed)
            );
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
enum Armed {
    Set,
    Waiting,
    Failed,
}

extern "system" fn completed_value(this: This) -> u64 {
    let value = abi::<Fence>(this).value.load(Ordering::Acquire);
    diag::polled(fence_address(this), value);
    value
}

extern "system" fn fence_flags(this: This) -> u32 {
    abi::<Fence>(this).flags
}

extern "system" fn fence_address(this: This) -> u64 {
    (&raw const abi::<Fence>(this).value) as u64
}

fn set_fence(this: This, value: u64) {
    abi::<Fence>(this).advance(value, set_event);
}

extern "system" fn fence_signal(this: This, value: u64) -> HRESULT {
    diag::note(FENCE, 0x50 / 8);
    diag::signalled(fence_address(this), value);
    set_fence(this, value);
    S_OK
}

extern "system" fn set_event_on_completion(
    this: This,
    wanted: u64,
    handle: *mut c_void,
) -> HRESULT {
    diag::note(FENCE, 0x48 / 8);
    let fence = abi::<Fence>(this);
    if handle.is_null() {
        let _timed = scope(Cat::FenceWait);
        fence.block_until(wanted);
        return S_OK;
    }
    if !cfg!(windows) {
        return E_NOTIMPL;
    }
    let armed = fence.arm(wanted, handle as usize, set_event);
    if crate::signals::enabled() {
        crate::signals::armed(handle as usize, fence_address(this), wanted, &format!("{armed:?}"));
    }
    match armed {
        Armed::Set | Armed::Waiting => S_OK,
        Armed::Failed => E_FAIL,
    }
}

fn set_event(handle: usize) -> bool {
    crate::signals::signalled("fence SetEvent", handle);
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetEvent(handle: *mut c_void) -> i32;
        }
        // SAFETY: the caller owns the Windows event and keeps it open until signaled.
        unsafe { SetEvent(handle as *mut c_void) != 0 }
    }
    #[cfg(not(windows))]
    {
        let _ = handle;
        false
    }
}

static FENCE_TABLE: Table = {
    let mut t = table(FENCE, false);
    install!(t; 0x40 => completed_value, 0x48 => set_event_on_completion,
        0x50 => fence_signal, 0x58 => fence_flags, 0x60 => fence_address);
    t
};

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_proto::calls::{Write32BitValueBottomOfPipeX, Write64BitValueBottomOfPipeX};
    use tessera_proto::object::ObjectId;

    fn fence(initial: u64) -> Fence {
        Fence {
            header: ObjectHeader::new(&FENCE_TABLE),
            value: AtomicU64::new(initial),
            flags: 0,
            waiters: Tracked::with_default(LockId::Fence),
            changed: Condvar::new(),
            blocked: AtomicU32::new(0),
        }
    }

    /// A fence on the heap that is in the registry, as `create_fence` makes them.
    fn registered(initial: u64) -> Box<Fence> {
        let f = Box::new(fence(initial));
        crate::fence_registry::insert((&raw const f.value) as u64, (&*f as *const Fence).cast::<Object>() as usize);
        f
    }

    #[test]
    fn a_store_into_a_fence_value_sets_the_events_it_reaches() {
        let f = registered(0);
        let at = (&raw const f.value) as u64;
        f.arm(5, 100, |_| true);
        f.arm(9, 200, |_| true);
        let mut set = Vec::new();
        // The title's store: the memory changes first, as `bottom_store::write` does.
        f.value.store(5, Ordering::Release);
        let before = diag::FENCE_STORES.load(Ordering::Relaxed);
        after_store(at, 8, |h| {
            set.push(h);
            true
        });
        assert_eq!(set, [100]);
        assert_eq!(f.waiters.lock().len(), 1, "the event for 9 stays armed");
        assert!(diag::FENCE_STORES.load(Ordering::Relaxed) > before);
        // A store of a smaller value: the memory holds it, nothing is set, the value is not moved by us.
        f.value.store(2, Ordering::Release);
        after_store(at, 4, |h| {
            set.push(h);
            true
        });
        assert_eq!(set, [100]);
        assert_eq!(f.value.load(Ordering::Relaxed), 2);
        // A store elsewhere is not a fence store.
        assert_eq!(crate::fence_registry::with_fence(at + 8, 4, |_, _| {}), 0);
        crate::fence_registry::remove(at);
    }

    #[test]
    fn a_store_into_a_fence_value_wakes_a_blocked_thread() {
        struct Shared<'a>(&'a Fence);
        // SAFETY: the fence's table pointer is a static; its state is atomics and a mutex.
        unsafe impl Send for Shared<'_> {}
        let f = registered(0);
        let at = (&raw const f.value) as u64;
        let shared = Shared(&f);
        std::thread::scope(|scope| {
            let t = scope.spawn(move || {
                let shared = shared;
                shared.0.block_until(3);
            });
            while f.blocked.load(Ordering::Relaxed) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            f.value.store(3, Ordering::Release);
            after_store(at, 8, |_| true);
            t.join().unwrap();
        });
        assert_eq!(f.blocked.load(Ordering::Relaxed), 0);
        crate::fence_registry::remove(at);
    }

    #[test]
    fn a_dropped_fence_leaves_the_registry() {
        let f = registered(0);
        let at = (&raw const f.value) as u64;
        assert_eq!(crate::fence_registry::with_fence(at, 8, |_, _| {}), 1);
        drop(f);
        assert_eq!(crate::fence_registry::with_fence(at, 8, |_, _| {}), 0);
    }

    #[test]
    fn a_signal_wakes_the_events_it_reaches_and_keeps_the_rest() {
        let f = fence(0);
        let mut set = Vec::new();
        assert_eq!(f.arm(5, 100, |h| {
            set.push(h);
            true
        }), Armed::Waiting);
        assert_eq!(f.arm(9, 200, |h| {
            set.push(h);
            true
        }), Armed::Waiting);
        assert!(set.is_empty());
        f.advance(5, |h| {
            set.push(h);
            true
        });
        assert_eq!(set, [100]);
        assert_eq!(f.value.load(Ordering::Relaxed), 5);
        f.advance(9, |h| {
            set.push(h);
            true
        });
        assert_eq!(set, [100, 200]);
        assert!(f.waiters.lock().is_empty());
    }

    #[test]
    fn an_event_for_a_reached_value_is_set_at_once() {
        let f = fence(7);
        let mut set = Vec::new();
        assert_eq!(f.arm(7, 1, |h| {
            set.push(h);
            true
        }), Armed::Set);
        assert_eq!(set, [1]);
        assert_eq!(f.arm(8, 2, |_| true), Armed::Waiting);
        assert_eq!(f.arm(3, 3, |_| false), Armed::Failed);
    }

    #[test]
    fn an_event_that_cannot_be_set_stays_armed() {
        let f = fence(0);
        f.arm(1, 5, |_| true);
        f.advance(1, |_| false);
        assert_eq!(f.waiters.lock().len(), 1);
    }

    #[test]
    fn a_blocking_wait_returns_when_another_thread_signals() {
        struct Shared<'a>(&'a Fence);
        // SAFETY: the fence's table pointer is a static; its state is atomics and a mutex.
        unsafe impl Send for Shared<'_> {}
        let f = fence(0);
        let shared = Shared(&f);
        std::thread::scope(|scope| {
            let t = scope.spawn(move || {
                let shared = shared;
                shared.0.block_until(3);
            });
            std::thread::sleep(std::time::Duration::from_millis(20));
            f.advance(3, |_| true);
            t.join().unwrap();
        });
        // Already reached: no block.
        f.block_until(2);
    }

    fn write_words(records: &[(u32, u64)]) -> Vec<u64> {
        let mut words = Records::default();
        for &(kind, value) in records {
            match kind {
                32 => words.push(ObjectId::NULL, &Write32BitValueBottomOfPipeX { address: 0x1000 + value, value: value as u32, flush: 0, flags: 0 }),
                _ => words.push(ObjectId::NULL, &Write64BitValueBottomOfPipeX { address: 0x2000 + value, value, flush: 0, flags: kind }),
            }
            .unwrap();
        }
        words.as_slice().to_vec()
    }

    #[test]
    fn bottom_of_pipe_writes_are_found_and_timestamps_filled() {
        // 32 = the 32-bit form; 0 = 64-bit plain value; 1 = GPU timestamp; 2 = system timestamp.
        let words = write_words(&[(32, 1244), (0, 7), (1, 8), (2, 9)]);
        let found: Vec<_> = bottom_writes(&words, 111, 222).collect();
        assert_eq!(
            found,
            [
                BottomWrite { address: 0x1000 + 1244, value: 1244, bytes: 4, timestamp: 0 },
                BottomWrite { address: 0x2007, value: 7, bytes: 8, timestamp: 0 },
                BottomWrite { address: 0x2008, value: 111, bytes: 8, timestamp: 1 },
                BottomWrite { address: 0x2009, value: 222, bytes: 8, timestamp: 2 },
            ]
        );
    }

    #[test]
    fn writes_are_applied_in_order_and_failures_counted() {
        let words = write_words(&[(32, 1), (0, 2), (32, 3)]);
        let mut stored = Vec::new();
        let failed = apply_with(&words, 1, 1, |address, value, bytes| {
            stored.push((address, value, bytes));
            address != 0x2002
        });
        assert_eq!(failed, 1);
        assert_eq!(stored.len(), 3);
        assert_eq!(stored[0], (0x1001, 1, 4));
        assert_eq!(apply_with(&[], 1, 1, |_, _, _| true), 0);
    }

    #[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
    #[test]
    fn windows_bottom_of_pipe_completion_preserves_order_and_timestamps() {
        use crate::backend::{Context, NullBackend};
        use crate::completion::Item;

        let context = Context::new(true, Box::new(NullBackend::default()));
        let guarded = std::env::var("TESSERA_SHIM_GUARDED_BOP_WRITES").as_deref() == Ok("1");
        for deferred in [false, true] {
            let mut values = [0u64; 4];
            let base = values.as_mut_ptr() as u64;
            let mut words = Records::default();
            words.push(ObjectId::NULL, &Write64BitValueBottomOfPipeX {
                address: base, value: 0x1234_5678_fedc_ba98, flush: 0, flags: 0,
            }).unwrap();
            words.push(ObjectId::NULL, &Write32BitValueBottomOfPipeX {
                address: base, value: 0x1122_3344, flush: 0, flags: 0,
            }).unwrap();
            for flag in [1, 2] {
                words.push(ObjectId::NULL, &Write64BitValueBottomOfPipeX {
                    address: base + flag as u64 * 8, value: 0, flush: 0, flags: flag,
                }).unwrap();
            }
            // An unaligned target goes through WriteProcessMemory in either mode.
            words.push(ObjectId::NULL, &Write32BitValueBottomOfPipeX {
                address: base + 25, value: 0xffff_0011, flush: 0, flags: 0,
            }).unwrap();

            let fast_before = diag::GUARDED_STORES.load(Ordering::Relaxed);
            let slow_before = diag::WPM_STORES.load(Ordering::Relaxed);
            let (hits_before, misses_before) = (diag::BOP_CACHE_HITS.load(Ordering::Relaxed), diag::BOP_CACHE_MISSES.load(Ordering::Relaxed));
            let failures_before = diag::WRITE_FAILURES.load(Ordering::Relaxed);
            let gpu_before = (context.timestamp() / 10).max(1);
            let system_before = system_ticks();
            if deferred {
                let pending = bottom_writes(words.as_slice(), 0, 0).collect();
                context.register(2, Item::Writes(pending));
                context.complete(1);
                assert_eq!(values, [0; 4]);
                context.complete(2);
            } else {
                apply_bottom_writes(&context, words.as_slice());
            }
            let system_after = system_ticks();
            let gpu_after = (context.timestamp() / 10).max(1);

            assert_eq!(values[0], 0x1234_5678_1122_3344);
            assert!((gpu_before..=gpu_after).contains(&values[1]));
            assert!((system_before..=system_after).contains(&values[2]));
            assert_eq!(values[3], 0xffff_0011 << 8);
            assert_eq!(diag::WRITE_FAILURES.load(Ordering::Relaxed), failures_before);
            if crate::bop_cache::enabled() && guarded {
                let (hits, misses) = (diag::BOP_CACHE_HITS.load(Ordering::Relaxed), diag::BOP_CACHE_MISSES.load(Ordering::Relaxed));
                assert_eq!((hits - hits_before) + (misses - misses_before), 4, "every guarded store used the cache");
            }
            let fast_count = if guarded { 4 } else { 0 };
            assert_eq!(diag::GUARDED_STORES.load(Ordering::Relaxed) - fast_before, fast_count);
            assert_eq!(diag::WPM_STORES.load(Ordering::Relaxed) - slow_before, 5 - fast_count);
        }
    }

    #[test]
    fn page_runs_become_mappings() {
        let r = |address, kind, start, count| PageRangeEntry { address, kind, start, count };
        let m = mappings(&[r(0x100000, 0, 2, 3), r(0x400000, 1, 5, 2), r(0x800000, 2, 0, 1), r(0x900000, 3, 0, 4)], 0x7_0000_0000);
        assert_eq!(
            m,
            [
                (0x100000, 0x7_0002_0000, 3 * PAGE),
                (0x400000, 0x7_0005_0000, PAGE),
                (0x410000, 0x7_0005_0000, PAGE),
                (0x800000, 0, PAGE),
            ]
        );
    }
}

#[cfg(test)]
mod retail_plane_tests {
    use super::*;
    use tessera_proto::object::{ObjectKind, ObjectId};

    fn prefix(resource: u32) -> Plane {
        Plane {
            token: 0x11,
            resource: ObjectId::new(ObjectKind::Resource, resource).unwrap(),
            resource_count: 1,
        }
    }

    /// A retail plane whose rect array and placement base live in this array: the pointers are taken
    /// from it so the test reads what the title would pass.
    #[repr(C, align(8))]
    struct WithRects {
        plane: RetailPlane,
        rect: Rect,
        dest: ViewRect,
    }

    fn retail(src: *const Rect, dest: *const ViewRect) -> RetailPlane {
        RetailPlane {
            prefix: PlanePrefix { token: 0x11, count: 1, resources: std::ptr::null() },
            src_rects: src,
            dest,
            color_space: 3,
            scale_filter: 1,
            extended_count: 0,
            _padding: 0,
            extended: std::ptr::null(),
            flags: 0,
        }
    }

    #[test]
    fn the_retail_tail_is_read_into_the_record() {
        let w = WithRects {
            plane: retail(std::ptr::null(), std::ptr::null()),
            rect: Rect { left: 8, top: 16, right: 1928, bottom: 1096 },
            dest: ViewRect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 },
        };
        let at = &w as *const WithRects;
        // SAFETY: `w` is alive and holds the rect and the placement base; only their addresses are taken.
        let (rect, dest) = unsafe { ((&raw const (*at).rect), (&raw const (*at).dest)) };
        let plane = RetailPlane { src_rects: rect, dest, ..retail(std::ptr::null(), std::ptr::null()) };
        let p = plane_params(prefix(7), Some(plane));
        assert_eq!(p.src_rect(), Some([8, 16, 1928, 1096]));
        assert_eq!(p.dest_rect(), Some([0.0, 0.0, 1.0, 1.0]));
        assert_eq!((p.token, p.resource_count, p.color_space, p.scale_filter, p.flags), (0x11, 1, 3, 1, 0));
        assert_eq!(p.resource, ObjectId::new(ObjectKind::Resource, 7).unwrap());
    }

    #[test]
    fn no_retail_tail_or_null_pointers_mean_whole_resource_and_full_coverage() {
        // The older layout passes only the prefix.
        let p = plane_params(prefix(7), None);
        assert_eq!((p.src_rect(), p.dest_rect()), (None, None));
        assert_eq!((p.color_space, p.scale_filter, p.flags), (0, 0, 0));
        // The retail layout with null rect array and base: the documented whole resource and full
        // coverage, and the other fields still recorded.
        let p = plane_params(prefix(7), Some(retail(std::ptr::null(), std::ptr::null())));
        assert_eq!((p.src_rect(), p.dest_rect()), (None, None));
        assert_eq!((p.color_space, p.scale_filter), (3, 1));
        // A plane without resources does not read a first rect even when the array is non-null.
        let mut no_res = retail(std::ptr::dangling(), std::ptr::null());
        no_res.prefix.count = 0;
        let p = plane_params(Plane { token: 1, resource: ObjectId::NULL, resource_count: 0 }, Some(no_res));
        assert_eq!(p.src_rect(), None);
    }

    #[test]
    fn the_retail_plane_is_72_bytes_with_the_prefix_first() {
        assert_eq!(size_of::<RetailPlane>(), 72);
        assert_eq!(size_of::<PlanePrefix>(), 24);
        // The prefix read at the 72-byte stride is the start of the retail plane.
        let w = WithRects {
            plane: retail(std::ptr::null(), std::ptr::null()),
            rect: Rect { left: 0, top: 0, right: 0, bottom: 0 },
            dest: ViewRect { left: 0.0, top: 0.0, right: 0.0, bottom: 0.0 },
        };
        let at = &w as *const WithRects;
        // SAFETY: `w` is alive and starts with the prefix.
        let p = unsafe { at.cast::<PlanePrefix>().read_unaligned() };
        assert_eq!((p.token, p.count), (0x11, 1));
    }
}
