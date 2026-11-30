use crate::diag::invalid;
use crate::log::shim_log;
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ptr::{self, NonNull};

use tessera_proto::calls::RtvView;
use tessera_proto::create::{
    ArgDesc, CreateCommandSignature, CreateDescriptorHeap, CreateQueryHeap, CreateRootSignature,
};
use tessera_proto::object::{ObjectId, ObjectKind};
use tessera_proto::pack::{Blob, Items, Words32};
use tessera_proto::views::{DefineShape, DefineView, PlacedView, VIEW_TAG, ViewRecord, view_kind};

use std::ops::Not;
use crate::object::*;

/// Bytes of resource and heap memory the shim has allocated and zero-filled (touching every page of it) and not yet freed.
pub(crate) static MEMORY_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) struct Memory {
    ptr: NonNull<u8>,
    layout: Layout,
    /// Set when the memory came from the title's allocator, with these attributes (it goes back
    /// there).
    from_title: Option<(u64, crate::hooks::FreeRoutine)>,
}

/// Allocation attributes for a committed resource's memory: allocator id, page size (bits 14-15:
/// 2 MiB pages from 2 MiB up, else 64 KiB), alignment as log2 (bits 24-28) and memory type (bits
/// 29-32: write-combined for GPU-only heaps, cacheable for the CPU-visible ones).
///
/// shortcut: the console runtime's own choice of page size and memory type is not known; this is
/// VIctory's guess. A title that checks the attributes it passed would see these.
pub(crate) fn resource_attributes(size: u64, alignment: u64, heap_kind: u32) -> u64 {
    const GRAPHICS_ALLOCATOR: u64 = 128 << 16;
    const DEFAULT_HEAP: u32 = 1;
    let pages: u64 = if size >= 2 << 20 { 2 } else { 1 };
    let memory: u64 = if heap_kind == DEFAULT_HEAP { 1 } else { 3 };
    let alignment = u64::from(alignment.max(1).trailing_zeros());
    GRAPHICS_ALLOCATOR | pages << 14 | alignment << 24 | memory << 29
}

impl Memory {
    pub(crate) fn new(bytes: u64, align: u64) -> Result<Self, HRESULT> {
        let layout = Layout::from_size_align(bytes.max(1) as usize, align as usize)
            .map_err(|_| invalid!())?;
        // SAFETY: layout has a nonzero, representable size and power-of-two alignment.
        let ptr = NonNull::new(unsafe { alloc_zeroed(layout) })
            .ok_or_else(|| crate::diag::failed!(E_OUTOFMEMORY, "own allocation of {bytes} bytes, alignment {align}"))?;
        MEMORY_BYTES.fetch_add(layout.size() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            ptr,
            layout,
            from_title: None,
        })
    }

    /// A committed resource's memory: from the title's allocator if the host named one, else ours.
    /// Zeroed either way.
    pub(crate) fn for_resource(size: u64, align: u64, heap_kind: u32) -> Result<Self, HRESULT> {
        match crate::hooks::allocator() {
            Some((alloc, free)) => Self::from_allocator(alloc, free, size, align, heap_kind),
            None => Self::new(size, align),
        }
    }

    pub(crate) fn from_allocator(
        alloc: crate::hooks::AllocRoutine,
        free: crate::hooks::FreeRoutine,
        size: u64,
        align: u64,
        heap_kind: u32,
    ) -> Result<Self, HRESULT> {
        let layout = Layout::from_size_align(size.max(1) as usize, align as usize)
            .map_err(|_| invalid!())?;
        let attributes = resource_attributes(size, align, heap_kind);
        let ptr = NonNull::new(alloc(layout.size(), attributes).cast::<u8>())
            .ok_or_else(|| crate::diag::failed!(E_OUTOFMEMORY, "the title's allocator returned null for {size} bytes, alignment {align}, heap kind {heap_kind}, attributes {attributes:#x}"))?;
        // The memory is zero-filled, which touches (commits) every page of it. `TESSERA_SHIM_ZERO_RESOURCES=0` leaves it as the
        // allocator gave it, for measuring how much of the process's memory this costs; the title's allocator may hand out
        // memory that is not zero (a block it freed), which a console's would not, so it is on by default.
        static ZERO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ZERO.get_or_init(|| std::env::var("TESSERA_SHIM_ZERO_RESOURCES").is_ok_and(|v| v.trim() == "0").not()) {
            // SAFETY: the allocator handed out `size` bytes.
            unsafe { ptr.as_ptr().write_bytes(0, layout.size()) };
        }
        MEMORY_BYTES.fetch_add(layout.size() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            ptr,
            layout,
            from_title: Some((attributes, free)),
        })
    }

    pub(crate) fn address(&self) -> u64 {
        self.ptr.as_ptr() as u64
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        MEMORY_BYTES.fetch_sub(self.layout.size() as u64, std::sync::atomic::Ordering::Relaxed);
        match self.from_title {
            Some((attributes, free)) => free(self.ptr.as_ptr().cast(), attributes),
            // SAFETY: this allocation is live and was made with the same layout.
            None => unsafe { dealloc(self.ptr.as_ptr(), self.layout) },
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct DescriptorDesc {
    kind: u32,
    count: u32,
    flags: u32,
    nodes: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Placement {
    address: u64,
    size: u64,
}

#[repr(C)]
struct DescriptorHeap {
    header: ObjectHeader,
    desc: DescriptorDesc,
    start: u64,
    _memory: Option<Memory>,
}

const _: () = assert!(std::mem::offset_of!(DescriptorHeap, start) == 0x20);

fn increment(kind: u32) -> u32 {
    [32, 16, 128, 128]
        .get(kind as usize)
        .copied()
        .unwrap_or_default()
}

pub(crate) extern "system" fn increment_size(_: This, kind: u32) -> u32 {
    increment(kind)
}

pub(crate) extern "system" fn descriptor_heap(
    this: This,
    desc: *const DescriptorDesc,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    if let Err(hr) = validate(DESCRIPTOR_HEAP, iid, out) {
        return hr;
    }
    let Some(d) = read(desc) else {
        return invalid!("CreateDescriptorHeap: null description");
    };
    let slot_bytes = increment(d.kind);
    if slot_bytes == 0 {
        return invalid!("CreateDescriptorHeap: kind {} count {} flags {:#x}", d.kind, d.count, d.flags);
    }
    let size = u64::from(d.count.max(1)) * u64::from(slot_bytes);
    let mut placed = None;
    if context(this).newer {
        // shortcut: the title passes the plain 16-byte description (measured: the call at its
        // image +0x1c7453f copies 16 bytes to its stack and calls slot 0x70), so the 16 bytes
        // after it are whatever its stack holds. As the old graphics layer did, a placement is
        // taken to be one only when its size equals the heap's own size; a real placement of
        // another size would be treated as no placement. The pair is only logged when it is
        // nonzero, so the next run shows what the title leaves there.
        // SAFETY: reads 16 bytes after the description, as the old layer did, as a hint only.
        let p = unsafe { desc.add(1).cast::<Placement>().read_unaligned() };
        if p.address != 0 && p.size == size && p.address.checked_add(size).is_some() {
            placed = Some(p.address);
        } else if p.address != 0 {
            shim_log!(
                "tessera-shim: CreateDescriptorHeap kind {} count {}: the 16 bytes after the description are address {:#x} size {:#x}; not a placement for a heap of {:#x} bytes",
                d.kind, d.count, p.address, p.size, size
            );
        }
    }
    let (start, memory) = match placed {
        Some(address) => (address, None),
        None => match Memory::new(size, 64) {
            Ok(memory) => (memory.address(), Some(memory)),
            Err(hr) => return hr,
        },
    };
    if crate::watch_probe::enabled() {
        crate::watch_probe::note_range(crate::watch_probe::Site::DescriptorHeap, start, size);
    }
    let Some(id) = next_id(ObjectKind::DescriptorHeap) else {
        return E_OUTOFMEMORY;
    };
    let heap = DescriptorHeap {
        header: ObjectHeader::new(&DESCRIPTOR_TABLE),
        desc: d,
        start,
        _memory: memory,
    };
    publish(
        allocate(this, DESCRIPTOR_HEAP, id, heap),
        out,
        &CreateDescriptorHeap {
            kind: d.kind,
            count: d.count,
            flags: d.flags,
            nodes: d.nodes,
            slot_bytes,
            placed: u32::from(placed.is_some()),
            start,
        },
    )
}

extern "system" fn heap_desc(this: This, out: *mut DescriptorDesc) {
    write(out, abi::<DescriptorHeap>(this).desc);
}

extern "system" fn heap_start(this: This) -> u64 {
    abi::<DescriptorHeap>(this).start
}

extern "system" fn sampler_border_table(_: This) -> u64 {
    missing::<DESCRIPTOR_HEAP, 11, false>();
    0
}

static DESCRIPTOR_TABLE: Table = {
    let mut t = table(DESCRIPTOR_HEAP, false);
    install!(t; 0x40 => heap_desc, 0x48 => heap_start, 0x50 => heap_start, 0x58 => sampler_border_table);
    t
};

const RTV: u32 = 6;
const DSV: u32 = 7;
const GENERATION: u32 = 1;

pub(crate) fn emit_view(
    this: This,
    handle: u64,
    kind: u32,
    resource: ObjectId,
    counter: ObjectId,
    payload: Option<&[u32]>,
) -> Option<[u32; 3]> {
    if handle == 0 {
        return None;
    }
    let _timed = crate::ledger::scope(crate::ledger::Cat::View);
    let mut state = context(this).state.lock();
    let words = payload.unwrap_or_default();
    let has_desc = u32::from(payload.is_some());
    state.inline.stat(kind).seen += 1;
    if let Some(token) = inline_record(&mut state, kind, words) {
        return Some(token);
    }
    if let Some(index) = state.views.lookup(kind, resource, counter, has_desc, words) {
        state.inline.stat(kind).hits += 1;
        return ViewRecord::Entry { index, generation: GENERATION }.encode();
    }
    state.inline.stat(kind).entries += 1;
    let index = state.views_made;
    let call = DefineView {
        index,
        generation: GENERATION,
        kind,
        resource,
        counter,
        has_desc,
        payload: Words32::Typed(words),
    };
    state.pending.push(ObjectId::NULL, &call).ok()?;
    state.views_made = index.checked_add(1)?;
    state.views.remember(kind, resource, counter, has_desc, words, index);
    ViewRecord::Entry {
        index,
        generation: GENERATION,
    }
    .encode()
}

/// The slot's record for a constant buffer view or a view of placed memory that needs no table entry, or `None` when the view
/// is another kind, the switch is off (`view_inline.rs`), or it does not fit a record (the caller then makes a table entry).
fn inline_record(state: &mut crate::backend::Definitions, kind: u32, words: &[u32]) -> Option<[u32; 3]> {
    if kind == view_kind::CONSTANT && state.inline.constant {
        let &[low, high, size] = words else {
            state.inline.stat(kind).unfit += 1;
            return None;
        };
        let token = ViewRecord::Constant { address: u64::from(low) | u64::from(high) << 32, size }.encode();
        match token {
            Some(_) => state.inline.stat(kind).inline += 1,
            None => state.inline.stat(kind).unfit += 1,
        }
        return token;
    }
    if kind == view_kind::PLACED && state.inline.placed {
        let token = placed_record(state, words);
        match token {
            Some(_) => state.inline.stat(kind).inline += 1,
            None => state.inline.stat(kind).unfit += 1,
        }
        return token;
    }
    None
}

fn placed_record(state: &mut crate::backend::Definitions, words: &[u32]) -> Option<[u32; 3]> {
    let view = PlacedView::decode(Words32::Typed(words))?;
    let (key, address) = state.inline.key_of(&view)?;
    let shape = match state.inline.find(&key) {
        Some(shape) => {
            state.inline.shape_hits += 1;
            shape
        }
        None => {
            let shape = match state.inline.next_shape() {
                Some(shape) => shape,
                None => {
                    state.inline.shape_full += 1;
                    return None;
                }
            };
            let call = DefineShape { shape, unordered: u32::from(key.0), resource_desc: key.1, rest: key.2 };
            state.pending.push(ObjectId::NULL, &call).ok()?;
            state.inline.add(key, shape);
            shape
        }
    };
    ViewRecord::Placed { shape, address }.encode()
}

fn shader_view(
    this: This,
    handle: u64,
    kind: u32,
    resource: This,
    counter: This,
    payload: Option<&[u32]>,
) {
    if let Some(token) = emit_view(this, handle, kind, id(resource), id(counter), payload) {
        write(handle as *mut [u32; 3], token);
    }
}

pub(crate) extern "system" fn cbv(this: This, p: *const [u32; 3], handle: u64) {
    if let Some(words) = read(p) {
        shader_view(
            this,
            handle,
            view_kind::CONSTANT,
            ptr::null(),
            ptr::null(),
            Some(&words),
        );
    }
}

pub(crate) extern "system" fn srv(this: This, resource: This, p: *const [u32; 10], handle: u64) {
    shader_view(
        this,
        handle,
        view_kind::SHADER,
        resource,
        ptr::null(),
        read(p).as_ref().map(|w| &w[..]),
    );
}

pub(crate) extern "system" fn uav(
    this: This,
    resource: This,
    counter: This,
    p: *const [u32; 10],
    handle: u64,
) {
    shader_view(
        this,
        handle,
        view_kind::UNORDERED,
        resource,
        counter,
        read(p).as_ref().map(|w| &w[..]),
    );
}

pub(crate) extern "system" fn sampler(this: This, p: *const [u32; 13], handle: u64) {
    if let Some(words) = read(p) {
        shader_view(
            this,
            handle,
            view_kind::SAMPLER,
            ptr::null(),
            ptr::null(),
            Some(&words),
        );
    }
}

pub(crate) extern "system" fn sampler2(_: This, _: *const u8, _: u64) {
    missing::<DEVICE, 130, false>();
}

pub(crate) extern "system" fn sampler_x(this: This, p: *const [u32; 27], handle: u64) {
    if let Some(words) = read(p) {
        shader_view(
            this,
            handle,
            view_kind::CONSOLE_SAMPLER,
            ptr::null(),
            ptr::null(),
            Some(&words),
        );
    }
}

fn raw_view(
    this: This,
    unordered: bool,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    if let (Some(resource), Some(desc)) = (read(resource), read(desc)) {
        let words = PlacedView { unordered, resource, desc }.encode();
        shader_view(
            this,
            handle,
            view_kind::PLACED,
            ptr::null(),
            ptr::null(),
            Some(&words),
        );
    }
}

pub(crate) extern "system" fn placed_srv(
    this: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    raw_view(this, false, resource, desc, handle);
}

pub(crate) extern "system" fn placed_uav(
    this: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    raw_view(this, true, resource, desc, handle);
}

fn set_target(this: This, kind: u32, resource: This, p: *const [u32; 6], handle: u64) {
    let desc = read(p);
    let resource = id(resource);
    // shortcut: proto has no target-view definition kinds. This shim uses private kind values and still inlines targets in list calls.
    if let Some([tag, index, generation]) = emit_view(
        this,
        handle,
        kind,
        resource,
        ObjectId::NULL,
        desc.as_ref().map(|w| &w[..]),
    ) {
        let mut slot = [0u32; 12];
        slot[..6].copy_from_slice(&[
            tag,
            index,
            generation,
            kind,
            resource.0,
            u32::from(desc.is_some()),
        ]);
        slot[6..].copy_from_slice(&desc.unwrap_or_default());
        write(handle as *mut [u32; 12], slot);
    }
}

pub(crate) extern "system" fn rtv(this: This, resource: This, p: *const [u32; 6], handle: u64) {
    set_target(this, RTV, resource, p, handle);
}

pub(crate) extern "system" fn dsv(this: This, resource: This, p: *const [u32; 6], handle: u64) {
    set_target(this, DSV, resource, p, handle);
}

pub(crate) fn target_view(handle: u64) -> RtvView {
    if let Some(
        [
            VIEW_TAG,
            _,
            _,
            RTV | DSV,
            resource,
            described,
            a,
            b,
            c,
            d,
            e,
            f,
        ],
    ) = read(handle as *const [u32; 12])
    {
        return RtvView {
            resource: ObjectId(resource),
            described,
            desc: [a, b, c, d, e, f],
        };
    }
    RtvView {
        resource: ObjectId::NULL,
        described: 0,
        desc: [0; 6],
    }
}

pub(crate) extern "system" fn copy_simple(_: This, count: u32, dst: u64, src: u64, kind: u32) {
    let stride = increment(kind) as usize;
    if dst != 0 && src != 0 && stride != 0 && count != 0 {
        // SAFETY: both caller-owned descriptor ranges cover the specified byte count. Overlap is allowed.
        unsafe { ptr::copy(src as *const u8, dst as *mut u8, count as usize * stride) };
    }
}

pub(crate) extern "system" fn copy_descriptors(
    this: This,
    dn: u32,
    dst: *const u64,
    ds: *const u32,
    sn: u32,
    src: *const u64,
    ss: *const u32,
    kind: u32,
) {
    let stride = u64::from(increment(kind));
    if stride == 0 {
        return;
    }
    let ranges = |starts: *const u64, sizes: *const u32, n: u32| {
        let sizes = slice(sizes, n as usize);
        slice(starts, n as usize)
            .iter()
            .copied()
            .enumerate()
            .map(move |(i, start)| (start, sizes.get(i).copied().unwrap_or(1)))
            .filter(|&(_, count)| count != 0)
    };
    let mut dst = ranges(dst, ds, dn);
    let mut to = 0;
    let mut room = 0;
    for (mut from, mut count) in ranges(src, ss, sn) {
        while count != 0 {
            if room == 0 {
                let Some(next) = dst.next() else { return };
                (to, room) = next;
            }
            let copied = count.min(room);
            copy_simple(this, copied, to, from, kind);
            count -= copied;
            room -= copied;
            let bytes = u64::from(copied) * stride;
            from += bytes;
            to += bytes;
        }
    }
}

#[repr(C)]
struct RootSignature {
    header: ObjectHeader,
    _blob: Vec<u8>,
}

pub(crate) extern "system" fn root_signature(
    this: This,
    _: u32,
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    if let Err(hr) = validate(ROOT, iid, out) {
        return hr;
    }
    if blob.is_null() || size == 0 {
        return invalid!();
    }
    let Some(id) = next_id(ObjectKind::RootSignature) else {
        return E_OUTOFMEMORY;
    };
    let blob = slice(blob, size);
    let object = RootSignature {
        header: ObjectHeader::new(&ROOT_TABLE),
        _blob: blob.to_vec(),
    };
    publish(
        allocate(this, ROOT, id, object),
        out,
        &CreateRootSignature {
            blob: Blob::Typed(blob),
        },
    )
}

#[repr(C)]
struct QueryHeap {
    header: ObjectHeader,
    _desc: [u32; 3],
}

pub(crate) extern "system" fn query_heap(
    this: This,
    desc: *const [u32; 3],
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    if let Err(hr) = validate(QUERY, iid, out) {
        return hr;
    }
    let Some([kind, count, nodes]) = read(desc) else {
        return invalid!();
    };
    let Some(id) = next_id(ObjectKind::QueryHeap) else {
        return E_OUTOFMEMORY;
    };
    let object = QueryHeap {
        header: ObjectHeader::new(&QUERY_TABLE),
        _desc: [kind, count, nodes],
    };
    publish(
        allocate(this, QUERY, id, object),
        out,
        &CreateQueryHeap { kind, count, nodes },
    )
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct SignatureDesc {
    stride: u32,
    count: u32,
    arguments: *const [u32; 4],
    nodes: u32,
}

#[repr(C)]
struct Signature {
    header: ObjectHeader,
    _desc: Vec<ArgDesc>,
    _stride: u32,
    _root: Retained,
}

pub(crate) extern "system" fn command_signature(
    this: This,
    desc: *const SignatureDesc,
    root: This,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    if let Err(hr) = validate(SIGNATURE, iid, out) {
        return hr;
    }
    let Some(d) = read(desc) else {
        return invalid!();
    };
    let args = slice(d.arguments, d.count as usize);
    if args.len() != d.count as usize {
        return invalid!();
    }
    let Some(id) = next_id(ObjectKind::CommandSignature) else {
        return E_OUTOFMEMORY;
    };
    let fields: Vec<_> = args.iter().map(|&fields| ArgDesc { fields }).collect();
    let object = Signature {
        header: ObjectHeader::new(&SIGNATURE_TABLE),
        _desc: fields.clone(),
        _stride: d.stride,
        _root: Retained::new(root),
    };
    publish(
        allocate(this, SIGNATURE, id, object),
        out,
        &CreateCommandSignature {
            stride: d.stride,
            root_signature: crate::object::id(root),
            arguments: Items::Typed(&fields),
        },
    )
}

static ROOT_TABLE: Table = table(ROOT, false);
static QUERY_TABLE: Table = table(QUERY, false);
static SIGNATURE_TABLE: Table = table(SIGNATURE, false);
