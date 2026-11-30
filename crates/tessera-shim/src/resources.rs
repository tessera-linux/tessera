use crate::diag::invalid;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use victory_formats::texture;

use tessera_proto::create::{
    CreateHeap, CreateResource, RegisterPagePool, UnregisterPagePool, how,
};
use tessera_proto::object::{ObjectId, ObjectKind};

use crate::definitions::Memory;
use crate::object::*;

const KIB64: u64 = 65536;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct HeapProperties {
    kind: u32,
    cpu_pages: u32,
    pool: u32,
    creation_nodes: u32,
    visible_nodes: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct HeapDesc {
    size: u64,
    properties: HeapProperties,
    alignment: u64,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ResourceDesc {
    dimension: u32,
    alignment: u64,
    width: u64,
    height: u32,
    depth_or_array_size: u16,
    mip_levels: u16,
    format: u32,
    sample_count: u32,
    sample_quality: u32,
    layout: u32,
    flags: u32,
}

const _: () = assert!(size_of::<ResourceDesc>() == 56);

#[repr(C)]
struct Heap {
    header: ObjectHeader,
    desc: HeapDesc,
    memory: Memory,
}

#[repr(C)]
struct Resource {
    header: ObjectHeader,
    desc: ResourceDesc,
    properties: HeapProperties,
    flags: u32,
    address: u64,
    validation_flags: AtomicU32,
    _placement: Retained,
    _memory: Option<Memory>,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct AllocationInfo {
    size: u64,
    alignment: u64,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct AllocationInfo1 {
    offset: u64,
    alignment: u64,
    size: u64,
}

#[repr(C)]
pub(crate) struct ResourceDesc1 {
    desc: ResourceDesc,
    mip_region: [u32; 3],
}

const _: () = assert!(size_of::<ResourceDesc1>() == 72);

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct PlacedFootprint {
    offset: u64,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    row_pitch: u32,
}

fn align(value: u64, alignment: u64) -> Option<u64> {
    alignment.is_power_of_two().then_some(())?;
    Some(value.checked_add(alignment - 1)? & !(alignment - 1))
}

impl ResourceDesc {
    fn mips(self) -> Option<u32> {
        if self.width == 0 || self.height == 0 || self.depth_or_array_size == 0 {
            return None;
        }
        let depth = if self.dimension == 4 {
            u64::from(self.depth_or_array_size)
        } else {
            1
        };
        let max = self.width.max(self.height.into()).max(depth);
        let mips = max.ilog2() + 1;
        let given = u32::from(self.mip_levels);
        if given == 0 {
            Some(mips)
        } else {
            // shortcut: more mips than the chain has are accepted (the old layer did; the extra
            // levels are 1x1 here). A title that asks for them and reads sizes back would see
            // sizes a PC runtime would have refused.
            Some(given)
        }
    }

    fn footprint(self, index: u32) -> Option<(PlacedFootprint, u32, u64)> {
        if self.dimension == 1 && index == 0 {
            let width = u32::try_from(self.width).ok()?;
            return Some((
                PlacedFootprint {
                    offset: 0,
                    format: self.format,
                    width,
                    height: 1,
                    depth: 1,
                    row_pitch: u32::try_from(align(self.width, 256)?).ok()?,
                },
                1,
                self.width,
            ));
        }
        if !matches!(self.dimension, 2..=4) {
            return None;
        }
        let mips = self.mips()?;
        let arrays = if self.dimension == 4 {
            1
        } else {
            u32::from(self.depth_or_array_size)
        };
        if index >= mips * arrays {
            return None;
        }
        let level = index % mips;
        let width = u32::try_from(self.width.checked_shr(level).unwrap_or(0).max(1)).ok()?;
        let height = self.height.checked_shr(level).unwrap_or(0).max(1);
        let depth = if self.dimension == 4 {
            u32::from(self.depth_or_array_size)
                .checked_shr(level)
                .unwrap_or(0)
                .max(1)
        } else {
            1
        };
        let (block_width, block_height, bytes) = format_block(self.format)?;
        let row_bytes = u64::from(width.div_ceil(block_width)) * bytes;
        let row_pitch = u32::try_from(align(row_bytes, 256)?).ok()?;
        Some((
            PlacedFootprint {
                offset: 0,
                format: self.format,
                width,
                height,
                depth,
                row_pitch,
            },
            height.div_ceil(block_height),
            row_bytes,
        ))
    }

    /// The chain length the old layer used for the fallback size: a given count as is, else the
    /// full chain down to 1x1 (3D textures count their depth).
    fn chain_length(self) -> u32 {
        let depth = if self.dimension == 4 {
            u64::from(self.depth_or_array_size)
        } else {
            1
        };
        match self.mip_levels {
            0 => 64 - self.width.max(self.height.into()).max(depth).max(1).leading_zeros(),
            n => u32::from(n),
        }
    }

    /// A texture's layout in console memory, from the console layout library (`victory-formats`,
    /// the library the HLE's `xg` module serves). `layout` is `0x100 | swizzle mode`; 1 is linear;
    /// 0 lets the library pick by use (depth, render target, else the 4 KiB standard mode).
    /// Copied from the old layer's `texture_layout`, which ran the title into gameplay.
    fn console_layout(self) -> Option<texture::Texture> {
        use texture::{Dimension, Swizzle, TextureDesc};
        const TEXTURE_1D: u32 = 2;
        const TEXTURE_2D: u32 = 3;
        const TEXTURE_3D: u32 = 4;
        const RENDER_TARGET: u32 = 1;
        const DEPTH: u32 = 2;
        let dimension = match self.dimension {
            TEXTURE_1D => Dimension::Tex1d,
            TEXTURE_2D => Dimension::Tex2d,
            TEXTURE_3D => Dimension::Tex3d,
            _ => return None,
        };
        let swizzle = match self.layout {
            0 if dimension == Dimension::Tex1d => Swizzle::LINEAR,
            0 if self.flags & DEPTH != 0 => Swizzle::SW_64KB_Z_X,
            0 if self.flags & RENDER_TARGET != 0 => Swizzle::SW_64KB_R_X,
            0 => Swizzle::SW_4KB_S,
            1 => Swizzle::LINEAR,
            l if l & !0xff == 0x100 => Swizzle(l & 0xff),
            _ => return None,
        };
        texture::Texture::new(&TextureDesc {
            dimension,
            width: u32::try_from(self.width).ok()?,
            height: self.height,
            depth_or_array: u32::from(self.depth_or_array_size),
            mips: u32::from(self.mip_levels),
            format: self.format,
            samples: self.sample_count.max(1),
            swizzle,
        })
        .ok()
    }

    /// The size and alignment `GetResourceAllocationInfo*` and the creators give, formula for
    /// formula as the old layer's `footprint`: buffers their width; textures the console layout's
    /// size and alignment (a 4 KiB swizzle mode stays 4 KiB aligned, where a PC says 64 KiB; the
    /// title keeps these sizes in its own tables); formats the library does not know: every mip of
    /// every slice and sample packed, 64 KiB aligned.
    fn allocation(self) -> Option<AllocationInfo> {
        let (info, fallback) = self.allocation_unlogged()?;
        if self.dimension != 1 {
            log_texture_answer(&self, &info, fallback);
        }
        Some(info)
    }

    /// One short text of the description, for the memory ring.
    fn summary(&self) -> String {
        format!(
            "dim {} {}x{}x{} mips {} fmt {} samples {} layout {:#x} flags {:#x} asked-align {:#x}",
            self.dimension, self.width, self.height, self.depth_or_array_size, self.mip_levels,
            self.format, self.sample_count, self.layout, self.flags, self.alignment
        )
    }

    fn allocation_unlogged(self) -> Option<(AllocationInfo, bool)> {
        if self.dimension != 1
            && let Some(t) = self.console_layout()
        {
            let alignment = self.alignment.max(t.alignment);
            if !alignment.is_power_of_two() {
                return None;
            }
            return Some((
                AllocationInfo {
                    size: align(t.size, alignment)?,
                    alignment,
                },
                false,
            ));
        }
        let bytes = if self.dimension == 1 {
            self.width
        } else {
            let (block_width, block_height, element) = format_block(self.format)?;
            let (block, block_h) = (u64::from(block_width), u64::from(block_height));
            let (depth, slices) = if self.dimension == 4 {
                (u64::from(self.depth_or_array_size), 1)
            } else {
                (1, u64::from(self.depth_or_array_size))
            };
            let mut chain = 0u64;
            for mip in 0..self.chain_length().min(64) {
                let w = self.width.checked_shr(mip).unwrap_or(0).max(1).div_ceil(block);
                let h = u64::from(self.height)
                    .checked_shr(mip)
                    .unwrap_or(0)
                    .max(1)
                    .div_ceil(block_h);
                let d = depth.checked_shr(mip).unwrap_or(0).max(1);
                chain = chain.checked_add(w.checked_mul(h)?.checked_mul(d)?.checked_mul(element)?)?;
            }
            chain
                .checked_mul(slices)?
                .checked_mul(u64::from(self.sample_count.max(1)))?
        };
        if bytes == 0 {
            return None;
        }
        // shortcut: the old layer's fallback for formats the layout library lacks. The same
        // minimum alignment for multisampled textures (4 MiB) as `alignment`.
        let alignment = self.alignment.max(if self.sample_count > 1 { 4 << 20 } else { KIB64 });
        Some((
            AllocationInfo {
                size: align(bytes, KIB64)?,
                alignment,
            },
            true,
        ))
    }
}

/// Every distinct description already answered (the tuple of everything the answer depends on).
static SEEN_ANSWERS: crate::ledger::Tracked<Option<std::collections::HashSet<[u64; 10]>>> =
    crate::ledger::Tracked::new(crate::ledger::LockId::Answers, None);
/// At most this many distinct answers are logged.
const ANSWER_LINES: usize = 2_000;

/// One line for each distinct texture description and its answer (size, alignment), at most 2,000.
/// `fallback` marks an answer taken from the packed-chain fallback because the console layout
/// library did not give a layout for the description.
fn log_texture_answer(d: &ResourceDesc, info: &AllocationInfo, fallback: bool) {
    let key = [
        u64::from(d.dimension),
        d.width,
        u64::from(d.height),
        u64::from(d.depth_or_array_size),
        u64::from(d.mip_levels),
        u64::from(d.format),
        u64::from(d.sample_count),
        u64::from(d.layout) | u64::from(d.flags) << 32,
        d.alignment,
        u64::from(d.sample_quality),
    ];
    let mut seen = SEEN_ANSWERS.lock();
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() >= ANSWER_LINES || !seen.insert(key) {
        return;
    }
    crate::log::shim_log!(
        "tessera-shim: texture answer: dim {} {}x{}x{} mips {} fmt {} samples {} layout {:#x} flags {:#x} asked-align {:#x} -> size {:#x} align {:#x}{}",
        d.dimension, d.width, d.height, d.depth_or_array_size, d.mip_levels, d.format,
        d.sample_count, d.layout, d.flags, d.alignment, info.size, info.alignment,
        if fallback { " FALLBACK (no console layout for this description)" } else { "" }
    );
}

fn format_block(format: u32) -> Option<(u32, u32, u64)> {
    let bytes = match format {
        1..=4 => 16,
        5..=8 => 12,
        9..=22 | 102 => 8,
        23..=47 | 67 | 87..=93 | 100..=101 => 4,
        // shortcut: the console-only formats are sized as the old layer sized them (read in its
        // `resource.rs`: 116/117/189/191 four bytes, 118-120 three, 190 one). Their real layouts
        // (planes, 10-bit packing) can differ; the old layer used the console layout library.
        116 | 117 | 189 | 191 => 4,
        118..=120 => 3,
        48..=59 | 85..=86 | 115 => 2,
        60..=65 | 190 => 1,
        66 => return Some((8, 1, 1)),
        68..=69 | 107 => return Some((2, 1, 4)),
        108..=109 => return Some((2, 1, 8)),
        70..=72 | 79..=81 => return Some((4, 4, 8)),
        73..=78 | 82..=84 | 94..=99 => return Some((4, 4, 16)),
        _ => return None,
    };
    Some((1, 1, bytes))
}

pub(crate) extern "system" fn create_heap(
    this: This,
    desc: *const HeapDesc,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Resource);
    if let Err(hr) = validate(HEAP, iid, out) {
        return hr;
    }
    let Some(desc) = read(desc) else {
        return invalid!("CreateHeap: null description");
    };
    if desc.size == 0 {
        return invalid!("CreateHeap: size 0, flags {:#x}", desc.flags);
    }
    let alignment = if desc.alignment == 0 {
        KIB64
    } else {
        desc.alignment
    };
    // shortcut: local backing lasts for the heap lifetime. Its bytes cannot be mapped to the renderer until pool integration.
    let memory = match Memory::new(desc.size, alignment) {
        Ok(m) => m,
        Err(hr) => return hr,
    };
    let Some(id) = next_id(ObjectKind::Heap) else {
        return E_OUTOFMEMORY;
    };
    let properties = desc.properties;
    crate::diag::memory_note(format!(
        "CreateHeap size {:#x} alignment {:#x} flags {:#x} kind {} -> address {:#x}",
        desc.size, alignment, desc.flags, properties.kind, memory.address()
    ));
    crate::diag::note_unaligned("heap address", memory.address());
    let record = CreateHeap {
        size: desc.size,
        heap_kind: properties.kind,
        cpu_pages: properties.cpu_pages,
        pool: properties.pool,
        creation_nodes: properties.creation_nodes,
        visible_nodes: properties.visible_nodes,
        alignment,
        flags: desc.flags,
        address: memory.address(),
    };
    let heap = Heap {
        header: ObjectHeader::new(&HEAP_TABLE),
        desc,
        memory,
    };
    publish(allocate(this, HEAP, id, heap), out, &record)
}

enum Placement {
    Committed(HeapProperties, u32),
    Heap(This, u64),
    Address(u64),
}

const DEFAULT_HEAP: HeapProperties = HeapProperties {
    kind: 1,
    cpu_pages: 0,
    pool: 0,
    creation_nodes: 1,
    visible_nodes: 1,
};

fn create_resource(
    this: This,
    placement: Placement,
    d: ResourceDesc,
    state: u32,
    clear: *const [u32; 5],
    out: Out,
) -> HRESULT {
    let Some(info) = d.allocation() else {
        return invalid!(
            "resource has no size: dimension {} width {} height {} depth/array {} mips {} format {} samples {} layout {:#x} alignment {:#x} flags {:#x}",
            d.dimension, d.width, d.height, d.depth_or_array_size, d.mip_levels, d.format, d.sample_count, d.layout, d.alignment, d.flags
        );
    };
    let (how, properties, flags, heap, offset, address, memory) = match placement {
        Placement::Committed(properties, flags) => {
            // shortcut: process-local allocation substitutes for the future pool. GPU use requires real pool backing.
            let memory = match Memory::for_resource(info.size, info.alignment, properties.kind) {
                Ok(m) => m,
                Err(hr) => return hr,
            };
            (
                how::COMMITTED,
                properties,
                flags,
                ptr::null(),
                0,
                memory.address(),
                Some(memory),
            )
        }
        Placement::Heap(heap, offset) => {
            crate::diag::note_unaligned("placed resource offset", offset);
            if heap.is_null() || !offset.is_multiple_of(info.alignment) {
                return invalid!("placed resource: heap null {} offset {:#x} alignment {:#x} size {:#x}", heap.is_null(), offset, info.alignment, info.size);
            }
            let h = abi::<Heap>(heap);
            let Some(end) = offset.checked_add(info.size) else {
                return invalid!();
            };
            if end > h.desc.size {
                return invalid!("placed resource ends at {:#x}, past its heap of {:#x}", end, h.desc.size);
            }
            (
                how::PLACED,
                h.desc.properties,
                h.desc.flags,
                heap,
                offset,
                h.memory.address() + offset,
                None,
            )
        }
        Placement::Address(address) => {
            crate::diag::note_unaligned("resource at address", address);
            if address == 0 || address.checked_add(info.size).is_none() {
                return invalid!("resource at address {:#x} size {:#x}", address, info.size);
            }
            (
                how::AT_ADDRESS,
                DEFAULT_HEAP,
                0,
                ptr::null(),
                0,
                address,
                None,
            )
        }
    };
    let Some(resource_id) = next_id(ObjectKind::Resource) else {
        return E_OUTOFMEMORY;
    };
    crate::diag::memory_note(format!(
        "CreateResource #{} how {} [{}] heap offset {:#x} -> address {:#x} size {:#x} align {:#x}",
        resource_id.index(), how, d.summary(), offset, address, info.size, info.alignment
    ));
    if crate::watch_probe::enabled() {
        crate::watch_probe::note_resource(
            d.dimension, how == how::COMMITTED, address, info.size, d.width, d.height, d.mip_levels, d.format,
        );
    }
    let clear = read(clear);
    let record = CreateResource {
        how,
        dimension: d.dimension,
        alignment: d.alignment,
        width: d.width,
        height: d.height,
        depth_or_array_size: d.depth_or_array_size.into(),
        mip_levels: d.mip_levels.into(),
        format: d.format,
        sample_count: d.sample_count,
        sample_quality: d.sample_quality,
        layout: d.layout,
        flags: d.flags,
        heap_kind: properties.kind,
        cpu_pages: properties.cpu_pages,
        pool: properties.pool,
        heap_flags: flags,
        initial_state: state,
        heap: id(heap),
        heap_offset: offset,
        address,
        size: info.size,
        clear_present: u32::from(clear.is_some()),
        clear: clear.unwrap_or_default(),
    };
    let resource = Resource {
        header: ObjectHeader::new(&RESOURCE_TABLE),
        desc: d,
        properties,
        flags,
        address,
        validation_flags: AtomicU32::new(0),
        _placement: Retained::new(heap),
        _memory: memory,
    };
    publish(
        allocate(this, RESOURCE, resource_id, resource),
        out,
        &record,
    )
}

pub(crate) extern "system" fn committed(
    this: This,
    props: *const HeapProperties,
    flags: u32,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const [u32; 5],
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Resource);
    if let Err(hr) = validate(RESOURCE, iid, out) {
        return hr;
    }
    let (Some(props), Some(desc)) = (read(props), read(desc)) else {
        return invalid!("committed resource: heap properties null {} description null {}", props.is_null(), desc.is_null());
    };
    create_resource(
        this,
        Placement::Committed(props, flags),
        desc,
        state,
        clear,
        out,
    )
}

pub(crate) extern "system" fn committed3(
    this: This,
    props: *const HeapProperties,
    flags: u32,
    desc: *const ResourceDesc,
    layout: u32,
    clear: *const [u32; 5],
    protected: This,
    format_count: u32,
    _: *const u32,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Resource);
    if !protected.is_null() || format_count != 0 {
        write(out, ptr::null());
        return E_NOTIMPL;
    }
    committed(this, props, flags, desc, layout, clear, iid, out)
}

pub(crate) extern "system" fn placed(
    this: This,
    heap: This,
    offset: u64,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const [u32; 5],
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Resource);
    if let Err(hr) = validate(RESOURCE, iid, out) {
        return hr;
    }
    let Some(desc) = read(desc) else {
        return invalid!();
    };
    create_resource(this, Placement::Heap(heap, offset), desc, state, clear, out)
}

pub(crate) extern "system" fn addressed(
    this: This,
    address: u64,
    desc: *const ResourceDesc,
    layout: u32,
    clear: *const [u32; 5],
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Resource);
    if let Err(hr) = validate(RESOURCE, iid, out) {
        return hr;
    }
    let Some(desc) = read(desc) else {
        return invalid!();
    };
    create_resource(this, Placement::Address(address), desc, layout, clear, out)
}

fn allocation_list(
    descs: impl IntoIterator<Item = ResourceDesc>,
    each: *mut AllocationInfo1,
) -> AllocationInfo {
    fn calculate(
        descs: impl IntoIterator<Item = ResourceDesc>,
        each: *mut AllocationInfo1,
    ) -> Option<AllocationInfo> {
        let mut total = AllocationInfo {
            size: 0,
            alignment: KIB64,
        };
        for (i, desc) in descs.into_iter().enumerate() {
            let info = desc.allocation()?;
            let offset = align(total.size, info.alignment)?;
            total.alignment = total.alignment.max(info.alignment);
            total.size = offset.checked_add(info.size)?;
            if !each.is_null() {
                // SAFETY: this output array has one entry per description.
                unsafe {
                    each.add(i).write(AllocationInfo1 {
                        offset,
                        alignment: info.alignment,
                        size: info.size,
                    })
                };
            }
        }
        // The old layer did not round the total up to the total alignment, so a single 16 KiB
        // texture answered size 0x4000 (alignment 0x10000), not 0x10000. Same here.
        Some(total)
    }
    calculate(descs, each).unwrap_or(AllocationInfo {
        size: u64::MAX,
        alignment: 0,
    })
}

/// Puts one allocation-info answer in the memory ring (and the first description it was asked for).
fn note_allocation_info(name: &str, first: Option<&ResourceDesc>, count: u32, info: &AllocationInfo) {
    crate::diag::memory_note(format!(
        "{name} n={count} first=[{}] -> size {:#x} align {:#x}",
        first.map_or_else(|| "none".into(), ResourceDesc::summary),
        info.size,
        info.alignment
    ));
}

// The Windows virtual methods receive this after the hidden result pointer.
pub(crate) extern "system" fn allocation_info(
    out: *mut AllocationInfo,
    _: This,
    _: u32,
    count: u32,
    desc: *const ResourceDesc,
) -> *mut AllocationInfo {
    let descs = slice(desc, count as usize);
    let info = allocation_list(descs.iter().copied(), ptr::null_mut());
    note_allocation_info("GetResourceAllocationInfo", descs.first(), count, &info);
    write(out, info);
    out
}

pub(crate) extern "system" fn allocation_info1(
    out: *mut AllocationInfo,
    _: This,
    _: u32,
    count: u32,
    desc: *const ResourceDesc,
    each: *mut AllocationInfo1,
) -> *mut AllocationInfo {
    let descs = slice(desc, count as usize);
    let info = allocation_list(descs.iter().copied(), each);
    note_allocation_info("GetResourceAllocationInfo1", descs.first(), count, &info);
    write(out, info);
    out
}

pub(crate) extern "system" fn allocation_info2(
    out: *mut AllocationInfo,
    _: This,
    _: u32,
    count: u32,
    desc: *const ResourceDesc1,
    each: *mut AllocationInfo1,
) -> *mut AllocationInfo {
    let descs = slice(desc, count as usize);
    let info = allocation_list(descs.iter().map(|d| d.desc), each);
    note_allocation_info("GetResourceAllocationInfo2", descs.first().map(|d| &d.desc), count, &info);
    write(out, info);
    out
}

pub(crate) extern "system" fn custom_heap_properties(
    out: *mut HeapProperties,
    _: This,
    nodes: u32,
    kind: u32,
) -> *mut HeapProperties {
    let cpu_pages = match kind {
        1 => 1,
        2 | 3 => 3,
        _ => 0,
    };
    write(
        out,
        HeapProperties {
            kind: 4,
            cpu_pages,
            pool: u32::from(cpu_pages != 0),
            creation_nodes: nodes.max(1),
            visible_nodes: nodes.max(1),
        },
    );
    out
}

pub(crate) extern "system" fn copyable_footprints(
    _: This,
    desc: *const ResourceDesc,
    first: u32,
    count: u32,
    base: u64,
    layouts: *mut PlacedFootprint,
    rows: *mut u32,
    row_sizes: *mut u64,
    total: *mut u64,
) {
    fn place(d: ResourceDesc, index: u32, end: u64) -> Option<(PlacedFootprint, u32, u64, u64)> {
        let (mut fp, rows, row_bytes) = d.footprint(index)?;
        fp.offset = align(end, 512)?;
        let lines = u64::from(rows) * u64::from(fp.depth);
        let size = u64::from(fp.row_pitch)
            .checked_mul(lines.saturating_sub(1))?
            .checked_add(row_bytes)?;
        Some((fp, rows, row_bytes, fp.offset.checked_add(size)?))
    }

    let Some(desc) = read(desc) else {
        write(total, u64::MAX);
        return;
    };
    let mut end = base;
    for i in 0..count {
        let Some((fp, n, bytes, next)) = first
            .checked_add(i)
            .and_then(|index| place(desc, index, end))
        else {
            write(total, u64::MAX);
            return;
        };
        end = next;
        if !layouts.is_null() {
            write(layouts.wrapping_add(i as usize), fp);
        }
        if !rows.is_null() {
            write(rows.wrapping_add(i as usize), n);
        }
        if !row_sizes.is_null() {
            write(row_sizes.wrapping_add(i as usize), bytes);
        }
    }
    write(total, end - base);
}

pub(crate) extern "system" fn register_page_pool(
    this: This,
    address: u64,
    pages: u32,
    out: *mut usize,
) -> HRESULT {
    crate::diag::note(DEVICE, 0x250 / 8);
    if out.is_null() || pages == 0 || !address.is_multiple_of(KIB64) {
        return invalid!();
    }
    let mut definitions = context(this).state.lock();
    let handle = definitions.page_pools.len() + 1;
    if definitions
        .pending
        .push(
            ObjectId::NULL,
            &RegisterPagePool {
                handle: handle as u64,
                address,
                pages,
            },
        )
        .is_err()
    {
        return invalid!();
    }
    definitions.page_pools.push(Some((address, pages)));
    write(out, handle);
    S_OK
}

pub(crate) extern "system" fn unregister_page_pool(this: This, handle: usize) -> HRESULT {
    let mut definitions = context(this).state.lock();
    if !definitions
        .page_pools
        .get(handle.wrapping_sub(1))
        .is_some_and(Option::is_some)
    {
        return invalid!();
    }
    if definitions
        .pending
        .push(
            ObjectId::NULL,
            &UnregisterPagePool {
                handle: handle as u64,
            },
        )
        .is_err()
    {
        return invalid!();
    }
    definitions.page_pools[handle - 1] = None;
    S_OK
}

extern "system" fn heap_desc(this: This, out: *mut HeapDesc) {
    write(out, abi::<Heap>(this).desc);
}

extern "system" fn heap_address(this: This) -> u64 {
    abi::<Heap>(this).memory.address()
}

extern "system" fn resource_address(this: This) -> u64 {
    abi::<Resource>(this).address
}

extern "system" fn map(this: This, _: u32, _: *const c_void, out: *mut *mut u8) -> HRESULT {
    write(out, resource_address(this) as *mut u8);
    S_OK
}

extern "system" fn unmap(_: This, _: u32, _: *const c_void) {}

extern "system" fn get_desc(this: This, out: *mut ResourceDesc) {
    write(out, abi::<Resource>(this).desc);
}

extern "system" fn get_desc1(out: *mut ResourceDesc1, this: This) -> *mut ResourceDesc1 {
    // shortcut: the shim does not retain sampler feedback region information. Feedback textures need it.
    write(
        out,
        ResourceDesc1 {
            desc: abi::<Resource>(this).desc,
            mip_region: [0; 3],
        },
    );
    out
}

extern "system" fn placement_desc(out: *mut ResourceDesc, this: This) -> *mut ResourceDesc {
    // shortcut: returns the saved description. A caller needing chosen tiling needs the backend's resolved layout.
    write(out, abi::<Resource>(this).desc);
    out
}

extern "system" fn validation_flags(this: This) -> u32 {
    abi::<Resource>(this)
        .validation_flags
        .load(Ordering::Relaxed)
}

extern "system" fn set_validation_flags(this: This, value: u32) {
    // shortcut: stores the flags only. No validation work is attached to the null backend.
    abi::<Resource>(this)
        .validation_flags
        .store(value, Ordering::Relaxed);
}

extern "system" fn heap_properties(
    this: This,
    props: *mut HeapProperties,
    flags: *mut u32,
) -> HRESULT {
    let resource = abi::<Resource>(this);
    write(props, resource.properties);
    write(flags, resource.flags);
    S_OK
}

static HEAP_TABLE: Table = {
    let mut t = table(HEAP, false);
    install!(t; 0x40 => heap_desc, 0x50 => heap_address);
    t
};

static RESOURCE_TABLE: Table = {
    let mut t = table(RESOURCE, false);
    install!(t;
        0x40 => map, 0x48 => unmap, 0x50 => get_desc, 0x58 => resource_address,
        0x70 => heap_properties, 0x78 => placement_desc, 0x80 => validation_flags, 0x88 => set_validation_flags, 0x98 => get_desc1,
    );
    t
};

#[cfg(test)]
mod size_tests {
    use super::*;

    fn tex(width: u64, height: u32, format: u32, layout: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width,
            height,
            depth_or_array_size: 1,
            mip_levels: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout,
            flags: 0,
        }
    }

    #[test]
    fn a_4_kib_mode_texture_keeps_its_console_size_and_alignment() {
        let info = tex(64, 64, 28, 0).allocation().unwrap();
        assert_eq!(info.alignment, 4096);
        assert_eq!(info.size, 64 * 64 * 4);
        // The linear formula it replaced answered 64 KiB for the same description.
        assert_eq!(align(64 * 64 * 4, KIB64), Some(KIB64));
    }

    #[test]
    fn a_list_of_one_small_texture_keeps_its_size_and_asks_for_64_kib_alignment() {
        // The old layer's answer; the list total was once rounded up to 64 KiB here.
        let info = allocation_list([tex(64, 64, 28, 0)], ptr::null_mut());
        assert_eq!((info.size, info.alignment), (0x4000, KIB64));
        let mut each = [AllocationInfo1 { offset: 0, alignment: 0, size: 0 }; 2];
        let two = allocation_list([tex(64, 64, 28, 0), tex(64, 64, 28, 0)], each.as_mut_ptr());
        assert_eq!(two.size, 0x8000);
        assert_eq!((each[1].offset, each[1].size), (0x4000, 0x4000));
    }

    #[test]
    fn a_buffer_is_its_width_at_64_kib() {
        let mut d = tex(100, 1, 0, 0);
        d.dimension = 1;
        let info = d.allocation().unwrap();
        assert_eq!((info.size, info.alignment), (KIB64, KIB64));
    }
}
