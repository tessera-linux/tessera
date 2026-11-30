use crate::diag::invalid;
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::cell::UnsafeCell;
use std::ptr;

use tessera_proto::calls::*;
use tessera_proto::create::{CreateAllocator, CreateList};
use tessera_proto::object::{ObjectId, ObjectKind};
use tessera_proto::pack::{ArgWriter, Items, Words32};
use tessera_proto::record::{Opcode, WriteError};

use crate::backend::{Recording, Records};
use crate::definitions::target_view;
use crate::object::*;

#[repr(C)]
struct Allocator {
    header: ObjectHeader,
    kind: u32,
}

#[repr(C)]
struct List {
    header: ObjectHeader,
    kind: u32,
    put_and_limits: [u64; 5],
    reserved: [u32; 64],
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    extended_scratch: [u32; 256],
    state: UnsafeCell<State>,
}

const _: () = {
    assert!(std::mem::offset_of!(List, put_and_limits) == 0x18);
    assert!(std::mem::offset_of!(List, pipeline_shadow) == 0x540);
    assert!(std::mem::offset_of!(List, extended_scratch) == 0x560);
    assert!(std::mem::offset_of!(List, state) == 0x960);
};

struct State {
    records: Records,
    tag: u32,
    closed: bool,
    error: HRESULT,
    uploads: Vec<Upload>,
    allocator: Retained,
    pipeline: Retained,
    _alive: Alive,
}

struct Upload {
    address: *mut u8,
    layout: Layout,
}

impl Drop for Upload {
    fn drop(&mut self) {
        // SAFETY: this is the live allocation made with the same layout in allocate_upload.
        unsafe { dealloc(self.address, self.layout) };
    }
}

fn edit<T>(this: This, f: impl FnOnce(&mut State) -> T) -> T {
    // SAFETY: the command-list ABI requires callers to serialize recording and submission of a list.
    unsafe { f(&mut *abi::<List>(this).state.get()) }
}

pub(crate) fn recording(this: This) -> Option<Recording<'static>> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the caller submits a closed list and keeps it alive and immutable for the whole call.
    let state = unsafe { &*abi::<List>(this).state.get() };
    (state.closed && state.error == S_OK).then(|| Recording {
        tag: state.tag,
        words: state.records.as_slice(),
    })
}

fn append<'a>(this: This, call: &impl Call<'a>) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Recording);
    edit(this, |state| {
        if state.closed {
            return E_FAIL;
        }
        if state.error == S_OK {
            let before = state.records.used_words();
            if state.records.push(id(this), call).is_err() {
                state.error = invalid!();
            } else {
                crate::ledger::recorded(state.records.used_words() - before);
            }
        }
        state.error
    })
}

/// Lists made and lists freed since the process began (the difference is how many are alive), for the periodic line.
pub(crate) static LISTS_MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static LISTS_FREED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Counts a list's death.
struct Alive;

impl Drop for Alive {
    fn drop(&mut self) {
        LISTS_FREED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// What a list's recording buffer keeps after a `Reset` (1 MiB): a list that once held a bigger recording gives the rest back.
/// With this, the record memory the lists hold is at most their number times 1 MiB plus the recordings being made.
pub(crate) const KEEP_AFTER_RESET_WORDS: usize = 1 << 17;

pub(crate) extern "system" fn create_allocator(
    this: This,
    kind: u32,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    if let Err(hr) = validate(ALLOCATOR, iid, out) {
        return hr;
    }
    let Some(id) = next_id(ObjectKind::Allocator) else {
        return E_OUTOFMEMORY;
    };
    let allocator = Allocator {
        header: ObjectHeader::new(&ALLOCATOR_TABLE),
        kind,
    };
    publish(
        allocate(this, ALLOCATOR, id, allocator),
        out,
        &CreateAllocator { kind },
    )
}

extern "system" fn reset_allocator(_: This) -> HRESULT {
    S_OK
}

pub(crate) extern "system" fn create(
    this: This,
    _: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    if let Err(hr) = validate(LIST, iid, out) {
        return hr;
    }
    if allocator.is_null() || abi::<Allocator>(allocator).kind != kind {
        return invalid!();
    }
    let Some(list_id) = next_id(ObjectKind::List) else {
        return E_OUTOFMEMORY;
    };
    let context = context(this);
    let mut records = Records::with_words(4096);
    let reset = Reset {
        allocator: id(allocator),
        pipeline: id(pipeline),
    };
    records.push(list_id, &reset).expect("initial reset fits");
    let list = List {
        header: ObjectHeader::new(if context.newer {
            &NEW_TABLE
        } else {
            &OLD_TABLE
        }),
        kind,
        put_and_limits: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        extended_scratch: [0; 256],
        state: UnsafeCell::new(State {
            records,
            tag: context.next_recording(),
            closed: false,
            error: S_OK,
            uploads: Vec::new(),
            allocator: Retained::new(allocator),
            pipeline: Retained::new(pipeline),
            _alive: Alive,
        }),
    };
    LISTS_MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    publish(
        allocate(this, LIST, list_id, list),
        out,
        &CreateList {
            kind,
            allocator: reset.allocator,
            pipeline: reset.pipeline,
        },
    )
}

pub(crate) extern "system" fn create_x(
    this: This,
    desc: *const [u32; 4],
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let Some([kind, _, nodes, _]) = read(desc) else {
        return invalid!();
    };
    create(this, nodes, kind, allocator, pipeline, iid, out)
}

extern "system" fn get_type(this: This) -> u32 {
    abi::<List>(this).kind
}

extern "system" fn close(this: This) -> HRESULT {
    let hr = append(this, &Close {});
    if hr == S_OK {
        edit(this, |state| state.closed = true);
    }
    hr
}

fn restart<'a>(this: This, allocator: This, pipeline: This, call: &impl Call<'a>) -> HRESULT {
    if allocator.is_null() || abi::<Allocator>(allocator).kind != get_type(this) {
        return invalid!();
    }
    edit(this, |state| {
        if !state.closed && state.error == S_OK {
            return E_FAIL;
        }
        state.records.clear();
        state.records.shrink_to(KEEP_AFTER_RESET_WORDS);
        state.closed = false;
        state.error = S_OK;
        state.tag = context(this).next_recording();
        state.uploads.clear();
        state.allocator = Retained::new(allocator);
        state.pipeline = Retained::new(pipeline);
        state.records.push(id(this), call).expect("reset fits");
        S_OK
    })
}

extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    restart(
        this,
        allocator,
        pipeline,
        &Reset {
            allocator: id(allocator),
            pipeline: id(pipeline),
        },
    )
}

extern "system" fn reset_x(this: This, allocator: This, pipeline: This, flags: u32) -> HRESULT {
    restart(
        this,
        allocator,
        pipeline,
        &ResetX {
            allocator: id(allocator),
            pipeline: id(pipeline),
            flags,
        },
    )
}

macro_rules! record {
    ($($name:ident($($arg:ident: $ty:ty),*) => $op:ident { $($field:tt)* };)+) => {
        $(extern "system" fn $name(this: This, $($arg: $ty),*) {
            append(this, &$op { $($field)* });
        })+
    };
}

/// A root view set by address: the probe notes the window the native side would read from it.
macro_rules! root_view {
    ($($name:ident => $op:ident;)+) => {
        $(extern "system" fn $name(this: This, slot: u32, address: u64) {
            if crate::watch_probe::enabled() {
                crate::watch_probe::note_root_view(address);
            }
            append(this, &$op { slot, address });
        })+
    };
}

root_view! {
    compute_cbv => SetComputeRootConstantBufferView;
    graphics_cbv => SetGraphicsRootConstantBufferView;
    compute_srv => SetComputeRootShaderResourceView;
    graphics_srv => SetGraphicsRootShaderResourceView;
    compute_uav => SetComputeRootUnorderedAccessView;
    graphics_uav => SetGraphicsRootUnorderedAccessView;
}

record! {
    draw(vertex_count_per_instance: u32, instance_count: u32, start_vertex: u32, start_instance: u32) =>
        DrawInstanced { vertex_count_per_instance, instance_count, start_vertex, start_instance };
    draw_indexed(index_count_per_instance: u32, instance_count: u32, start_index: u32, base_vertex: i32, start_instance: u32) =>
        DrawIndexedInstanced { index_count_per_instance, instance_count, start_index, base_vertex, start_instance };
    dispatch(x: u32, y: u32, z: u32) => Dispatch { x, y, z };
    dispatch_x(x: u32, y: u32, z: u32, flags: u32) => DispatchX { x, y, z, flags };
    dispatch_mesh(x: u32, y: u32, z: u32) => DispatchMesh { x, y, z };
    dispatch_mesh_x(x: u32, flags: u64, indirect: u64, payload: u64) => DispatchMeshX { x, flags, indirect, payload };
    copy_buffer(dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64) =>
        CopyBufferRegion { dst: id(dst), src: id(src), dst_offset, src_offset, len };
    copy_resource(dst: This, src: This) => CopyResource { dst: id(dst), src: id(src) };
    copy_resource_x(dst: This, src: This, flags: u32) => CopyResourceX { dst: id(dst), src: id(src), flags };
    resolve(dst: This, dst_subresource: u32, src: This, src_subresource: u32, format: u32) =>
        ResolveSubresource { dst: id(dst), src: id(src), dst_subresource, src_subresource, format };
    topology(topology: u32) => IASetPrimitiveTopology { topology };
    stencil(value: u32) => OMSetStencilRef { value };
    pipeline(pipeline: This) => SetPipelineState { pipeline: id(pipeline) };
    begin_query(heap: This, kind: u32, index: u32) => BeginQuery { heap: id(heap), kind, index };
    end_query(heap: This, kind: u32, index: u32) => EndQuery { heap: id(heap), kind, index };
    resolve_queries(heap: This, kind: u32, first: u32, count: u32, dst: This, dst_offset: u64) =>
        ResolveQueryData { heap: id(heap), kind, first, count, dst: id(dst), dst_offset };
    compute_root(root: This) => SetComputeRootSignature { root_signature: id(root) };
    graphics_root(root: This) => SetGraphicsRootSignature { root_signature: id(root) };
    compute_table(slot: u32, handle: u64) => SetComputeRootDescriptorTable { slot, handle };
    graphics_table(slot: u32, handle: u64) => SetGraphicsRootDescriptorTable { slot, handle };
    compute_constant(slot: u32, value: u32, offset: u32) => SetComputeRoot32BitConstant { slot, value, offset };
    graphics_constant(slot: u32, value: u32, offset: u32) => SetGraphicsRoot32BitConstant { slot, value, offset };
    compute_constants(slot: u32, count: u32, values: *const u32, offset: u32) =>
        SetComputeRoot32BitConstants { slot, offset, values: Words32::Typed(slice(values, count as usize)) };
    graphics_constants(slot: u32, count: u32, values: *const u32, offset: u32) =>
        SetGraphicsRoot32BitConstants { slot, offset, values: Words32::Typed(slice(values, count as usize)) };
    indirect(signature: This, max_count: u32, arguments: This, arg_offset: u64, count: This, count_offset: u64) =>
        ExecuteIndirect { signature: id(signature), max_count, arguments: id(arguments), count: id(count), arg_offset, count_offset };
    copy_memory(dst: u64, src: u64, len: u64, flags: u32) => CopyMemoryToMemoryX { dst, src, len, flags };
    depth_bounds(min: f32, max: f32) => OMSetDepthBoundsX { min, max };
    write32(address: u64, value: u32, flush: u32, flags: u32) => Write32BitValueBottomOfPipeX { address, value, flush, flags };
    write64(address: u64, value: u64, flush: u32, flags: u32) => Write64BitValueBottomOfPipeX { address, value, flush, flags };
    depth_order(value: u32) => SetPixelShaderDepthForceZOrderX { value };
    sync_top(flags: u32, control: u32, address: u64, size: u64) => SyncTopOfPipeX { flags, control, address, size };
    sync_bottom(flags: u32, control: u32, address: u64, size: u64) => SyncBottomOfPipeX { flags, control, address, size };
    sample_mask(mask: u64) => OMSetSampleMaskX { mask };
}

extern "system" fn hint(this: This, feature: u64, value: u64) -> u64 {
    append(this, &DriverHintX { feature, value });
    // shortcut: VIctory returns zero. A caller that needs a backend-specific hint result needs backend feedback.
    0
}

extern "system" fn wait32(
    this: This,
    address: u64,
    comparison: u32,
    reference: u32,
    _mask: u32,
    _flags: u32,
) {
    // shortcut: proto has no mask or flags. Waits using them cannot be replayed exactly.
    append(
        this,
        &Wait32BitValueX {
            address,
            comparison,
            reference: reference.into(),
        },
    );
}

extern "system" fn wait64(this: This, address: u64, comparison: u32, reference: u64, _flags: u32) {
    // shortcut: proto has no flags. Waits using them cannot be replayed exactly.
    append(
        this,
        &Wait64BitValueX {
            address,
            comparison,
            reference,
        },
    );
}

extern "system" fn blend(this: This, p: *const [f32; 4]) {
    let factor = read(p);
    append(
        this,
        &OMSetBlendFactor {
            present: u32::from(factor.is_some()),
            factor: factor.unwrap_or_default(),
        },
    );
}

fn inline_items<T: Copy, U: Copy + tessera_proto::pack::Item, const N: usize>(
    data: &[T],
    default: U,
    convert: impl Fn(T) -> U,
    record: impl FnOnce(Items<'_, U>),
) {
    let mut local = [default; N];
    if let Some(room) = local.get_mut(..data.len()) {
        for (dst, src) in room.iter_mut().zip(data) {
            *dst = convert(*src);
        }
        record(Items::Typed(room));
    } else {
        let overflow: Vec<_> = data.iter().copied().map(convert).collect();
        record(Items::Typed(&overflow));
    }
}

extern "system" fn viewports(this: This, count: u32, p: *const [f32; 6]) {
    let convert = |[x, y, width, height, min_depth, max_depth]: [f32; 6]| Viewport {
        x,
        y,
        width,
        height,
        min_depth,
        max_depth,
    };
    inline_items::<_, _, 16>(
        slice(p, count as usize),
        convert([0.0; 6]),
        convert,
        |viewports| {
            append(this, &RSSetViewports { viewports });
        },
    );
}

fn rects(p: *const [i32; 4], count: u32, record: impl FnOnce(Items<'_, Rect>)) {
    let convert = |[left, top, right, bottom]: [i32; 4]| Rect {
        left,
        top,
        right,
        bottom,
    };
    inline_items::<_, _, 16>(slice(p, count as usize), convert([0; 4]), convert, record);
}

extern "system" fn scissors(this: This, count: u32, p: *const [i32; 4]) {
    rects(p, count, |rects| {
        append(this, &RSSetScissorRects { rects });
    });
}

extern "system" fn shading_rate(this: This, rate: u32, p: *const [u32; 2]) {
    let combiners = read(p);
    let [combiner0, combiner1] = combiners.unwrap_or_default();
    append(
        this,
        &RSSetShadingRate {
            rate,
            combiners_present: u32::from(combiners.is_some()),
            combiner0,
            combiner1,
        },
    );
}

extern "system" fn heaps(this: This, count: u32, p: *const This) {
    let handles = slice(p, count.min(2) as usize);
    let mut heaps = [ObjectId::NULL; 2];
    for (heap, &handle) in heaps.iter_mut().zip(handles) {
        *heap = id(handle);
    }
    append(
        this,
        &SetDescriptorHeaps {
            count: handles.len() as u32,
            heaps,
        },
    );
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BufferView {
    address: u64,
    size: u32,
    format_or_stride: u32,
}

extern "system" fn index_buffer(this: This, p: *const BufferView) {
    if crate::watch_probe::enabled()
        && let Some(v) = read(p)
    {
        crate::watch_probe::note_range(crate::watch_probe::Site::IndexBuffer, v.address, u64::from(v.size));
    }
    let mut call = IASetIndexBuffer {
        present: 0,
        address: 0,
        size: 0,
        format: 0,
    };
    if let Some(v) = read(p) {
        call = IASetIndexBuffer {
            present: 1,
            address: v.address,
            size: v.size,
            format: v.format_or_stride,
        };
    }
    append(this, &call);
}

extern "system" fn vertex_buffers(this: This, start_slot: u32, count: u32, p: *const BufferView) {
    let source = slice(p, (count as usize).min(MAX_VERTEX_BUFFERS));
    if crate::watch_probe::enabled() {
        for v in source {
            crate::watch_probe::note_range(crate::watch_probe::Site::VertexBuffer, v.address, u64::from(v.size));
        }
    }
    let mut views = [VertexBufferView {
        address: 0,
        size: 0,
        stride: 0,
    }; MAX_VERTEX_BUFFERS];
    for (dst, src) in views.iter_mut().zip(source) {
        *dst = VertexBufferView {
            address: src.address,
            size: src.size,
            stride: src.format_or_stride,
        };
    }
    // A null pointer unbinds the requested slots.
    append(
        this,
        &IASetVertexBuffers {
            start_slot,
            count: count.min(MAX_VERTEX_BUFFERS as u32),
            views,
        },
    );
}

extern "system" fn targets(this: This, count: u32, p: *const u64, range: i32, depth: *const u64) {
    let count = (count as usize).min(MAX_RENDER_TARGETS);
    let handles = slice(p, if range != 0 { count.min(1) } else { count });
    let mut views = [target_view(0); MAX_RENDER_TARGETS + 1];
    let mut present_mask = 0u32;
    let mut next = 0;
    for i in 0..count {
        let handle = if range != 0 {
            handles
                .first()
                .copied()
                .filter(|&start| start != 0)
                .map(|start| start + i as u64 * 128)
        } else {
            handles.get(i).copied()
        };
        if let Some(handle) = handle.filter(|&handle| handle != 0) {
            present_mask |= 1 << i;
            views[next] = target_view(handle);
            next += 1;
        }
    }
    let depth = read(depth).filter(|&handle| handle != 0);
    if let Some(depth) = depth {
        views[next] = target_view(depth);
        next += 1;
    }
    append(
        this,
        &OMSetRenderTargets {
            count: count as u32,
            depth_present: u32::from(depth.is_some()),
            present_mask,
            views: Items::Typed(&views[..next]),
        },
    );
}

extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    p: *const [i32; 4],
) {
    rects(p, count, |rects| {
        append(
            this,
            &ClearRenderTargetView {
                color: read(color).unwrap_or_default(),
                view: target_view(handle),
                rects,
            },
        );
    });
}

extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    p: *const [i32; 4],
) {
    rects(p, count, |rects| {
        append(
            this,
            &ClearDepthStencilView {
                flags,
                depth,
                stencil: stencil.into(),
                view: target_view(handle),
                rects,
            },
        );
    });
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TextureLocation {
    resource: This,
    kind: u32,
}

fn location(p: *const TextureLocation) -> CopyLocation {
    let empty = CopyLocation {
        resource: ObjectId::NULL,
        kind: 0,
        offset_or_subresource: 0,
        format: 0,
        width: 0,
        height: 0,
        depth: 0,
        row_pitch: 0,
    };
    let Some(location) = read(p) else {
        return empty;
    };
    // SAFETY: the copy-location union is aligned to eight bytes at offset 16.
    let union = unsafe { p.cast::<u8>().add(16) };
    let mut result = CopyLocation {
        resource: id(location.resource),
        kind: location.kind,
        ..empty
    };
    if location.kind == 1 {
        result.offset_or_subresource = read(union.cast()).unwrap();
        // SAFETY: a placed footprint carries the five words following the 64-bit offset.
        [
            result.format,
            result.width,
            result.height,
            result.depth,
            result.row_pitch,
        ] = unsafe { union.add(8).cast::<[u32; 5]>().read_unaligned() };
    } else {
        result.offset_or_subresource = u64::from(read::<u32>(union.cast()).unwrap());
    }
    result
}

fn source_box(p: *const [u32; 6]) -> Option<CopyBox> {
    read(p).map(|[left, top, front, right, bottom, back]| CopyBox {
        left,
        top,
        front,
        right,
        bottom,
        back,
    })
}

extern "system" fn copy_texture(
    this: This,
    dst: *const TextureLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const TextureLocation,
    bounds: *const [u32; 6],
) {
    append(
        this,
        &CopyTextureRegion {
            dst: location(dst),
            src: location(src),
            x,
            y,
            z,
            source_box: source_box(bounds),
            flags: 0,
        },
    );
}

extern "system" fn copy_texture_x(
    this: This,
    dst: *const TextureLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const TextureLocation,
    bounds: *const [u32; 6],
    flags: u32,
) {
    append(
        this,
        &CopyTextureRegionX {
            dst: location(dst),
            src: location(src),
            x,
            y,
            z,
            source_box: source_box(bounds),
            flags,
        },
    );
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LegacyBarrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

extern "system" fn barrier(this: This, count: u32, p: *const LegacyBarrier) -> u32 {
    let mut hr = S_OK;
    let convert = |b: LegacyBarrier| ResourceBarrierDesc {
        kind: b.kind,
        flags: b.flags,
        a: id(b.first),
        b: if b.kind == 1 {
            id(b.second as This).0
        } else {
            b.second as u32
        },
        before: (b.second >> 32) as u32,
        after: b.last as u32,
    };
    inline_items::<_, _, 32>(
        slice(p, count as usize),
        ResourceBarrierDesc {
            kind: 0,
            flags: 0,
            a: ObjectId::NULL,
            b: 0,
            before: 0,
            after: 0,
        },
        convert,
        |barriers| hr = append(this, &ResourceBarrier { barriers }),
    );
    hr as u32
}

#[repr(C)]
struct BarrierGroup {
    kind: u32,
    count: u32,
    data: *const u8,
}

struct BarrierInput<'a>(&'a [BarrierGroup]);

impl<'a> Call<'a> for BarrierInput<'a> {
    const OPCODE: Opcode = Opcode::Barrier;

    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        Barrier::begin(w, self.0.len() as u32)?;
        for group in self.0 {
            // shortcut: texture and global group sizes follow the PC ABI. A different console layout needs its own decoder.
            let stride = match group.kind {
                0 => 16,
                1 => 64,
                2 => 40,
                _ => return Err(WriteError::TooLong(0)),
            };
            let bytes = slice(group.data, group.count as usize * stride);
            if bytes.len() != group.count as usize * stride {
                return Err(WriteError::TooLong(0));
            }
            // shortcut: the proto layout stores raw group bytes, including resource pointers. Replay needs those fields translated.
            Barrier::put_group(w, group.kind, group.count, stride as u32, bytes)?;
        }
        Ok(())
    }

    fn decode(_: &'a [u64]) -> Option<Self> {
        None
    }
}

extern "system" fn barrier_groups(this: This, count: u32, p: *const BarrierGroup) {
    append(this, &BarrierInput(slice(p, count as usize)));
}

extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let Ok(layout) = Layout::from_size_align(size.max(1) as usize, alignment as usize) else {
        return ptr::null_mut();
    };
    // SAFETY: layout has nonzero size and a valid power-of-two alignment.
    let address = unsafe { alloc_zeroed(layout) };
    if address.is_null() {
        return address;
    }
    let upload = Upload { address, layout };
    if append(
        this,
        &AllocateFromCommandAllocatorX {
            size,
            alignment,
            address: address as u64,
        },
    ) != S_OK
    {
        return ptr::null_mut();
    }
    edit(this, |state| state.uploads.push(upload));
    address
}

const fn list_table(newer: bool) -> Table {
    let mut t = table(LIST, !newer);
    install!(t;
        0x40 => get_type, 0x48 => close, 0x50 => reset, 0x60 => draw, 0x68 => draw_indexed,
        0x70 => dispatch, 0x78 => copy_buffer, 0x80 => copy_texture, 0x88 => copy_resource,
        0x98 => resolve, 0xa0 => topology, 0xa8 => viewports, 0xb0 => scissors, 0xb8 => blend,
        0xc0 => stencil, 0xc8 => pipeline, 0xd0 => barrier, 0xe0 => begin_query,
        0xe8 => end_query, 0xf0 => resolve_queries, 0x100 => heaps, 0x108 => compute_root,
        0x110 => graphics_root, 0x118 => compute_table, 0x120 => graphics_table,
        0x128 => compute_constant, 0x130 => graphics_constant, 0x138 => compute_constants,
        0x140 => graphics_constants, 0x148 => compute_cbv, 0x150 => graphics_cbv,
        0x158 => compute_srv, 0x160 => graphics_srv, 0x168 => compute_uav, 0x170 => graphics_uav,
        0x178 => index_buffer, 0x180 => vertex_buffers, 0x190 => targets, 0x198 => clear_dsv,
        0x1a0 => clear_rtv,
    );
    let shift = if newer { 0 } else { 2 };
    let methods = [
        (0x1e8, indirect as *const ()),
        (0x1f0, copy_memory as *const ()),
        (0x230, depth_bounds as *const ()),
        (0x238, write32 as *const ()),
        (0x240, write64 as *const ()),
        (0x248, wait32 as *const ()),
        (0x250, wait64 as *const ()),
        (0x258, depth_order as *const ()),
        (0x280, dispatch_x as *const ()),
        (0x2a8, copy_texture_x as *const ()),
        (0x2b0, copy_resource_x as *const ()),
        (0x320, dispatch_mesh_x as *const ()),
        (0x328, hint as *const ()),
        (0x3f0, shading_rate as *const ()),
        (0x408, dispatch_mesh as *const ()),
        (0x418, sync_top as *const ()),
        (0x420, sync_bottom as *const ()),
        (0x458, reset_x as *const ()),
    ];
    let mut i = 0;
    while i < methods.len() {
        let (offset, method) = methods[i];
        t.0[offset / 8 - shift] = method;
        i += 1;
    }
    if newer {
        install!(t; 0x470 => sample_mask, 0x490 => barrier_groups, 0x4a0 => allocate_upload);
    }
    t
}

/// `SetAllocatorCallbackX`: the shim's lists never run out of room (the title records through calls,
/// not inlined packets), so the callback is never needed. Accepted and ignored, as VIctory does.
extern "system" fn ignore_callback() {}

static OLD_TABLE: Table = list_table(false);
static NEW_TABLE: Table = list_table(true);
static ALLOCATOR_TABLE: Table = {
    let mut t = table(ALLOCATOR, false);
    install!(t; 0x40 => reset_allocator, 0x48 => ignore_callback);
    t
};
