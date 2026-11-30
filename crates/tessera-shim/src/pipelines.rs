use crate::diag::invalid;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use tessera_proto::create::{
    CreatePipeline, PIPELINE_COMPUTE, PIPELINE_GRAPHICS_HEAD, PIPELINE_STREAM, ShaderRef, Subobject,
    Subobjects, subobject,
};
use tessera_proto::object::ObjectKind;
use tessera_proto::pack::{Blob, Items};

use crate::object::*;
type PipelineState = Vec<(u32, Vec<u8>)>;

#[repr(C)]
#[derive(Clone, Copy)]
struct Bytecode {
    data: *const u8,
    size: usize,
}

impl Bytecode {
    fn store(self, kind: u32, state: &mut Vec<(u32, Vec<u8>)>) -> Result<(), HRESULT> {
        if self.size != 0 {
            if self.data.is_null() {
                return Err(invalid!());
            }
            // shortcut: shader bytes are carried as stage subobjects until the backend can publish
            // separately hashed Shaders chunks. The current replay pipeline expects shader references.
            state.push((kind, slice(self.data, self.size).to_vec()));
        }
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct GraphicsHead {
    root: This,
    shaders: [Bytecode; 5],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ComputeHead {
    root: This,
    shader: Bytecode,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct StreamDesc {
    size: usize,
    data: *const u8,
}

#[repr(C)]
struct Pipeline {
    header: ObjectHeader,
    packet: [u32; 8],
    // The state (with the shader bytes) is not kept: it is in the creation record, and a pipeline object that kept its own
    // copy held every container once more for as long as the pipeline lived (84,246 pipelines in the recorded boot).
    _root: Retained,
}

const _: () = assert!(std::mem::offset_of!(Pipeline, packet) == 0x10);

/// Containers whose bytes crossed in a pipeline definition, and those a later pipeline named by hash instead.
pub(crate) static SHADERS_SENT: AtomicU64 = AtomicU64::new(0);
pub(crate) static SHADER_BYTES_SENT: AtomicU64 = AtomicU64::new(0);
pub(crate) static SHADERS_REUSED: AtomicU64 = AtomicU64::new(0);
pub(crate) static SHADER_BYTES_SAVED: AtomicU64 = AtomicU64::new(0);

fn is_shader(kind: u32) -> bool {
    matches!(kind, subobject::VS | subobject::PS | subobject::DS | subobject::HS | subobject::GS | subobject::CS | subobject::AS | subobject::MS)
}

fn make(this: This, kind: u32, root: This, state: PipelineState, out: Out) -> HRESULT {
    let Some(pipeline_id) = next_id(ObjectKind::Pipeline) else {
        return E_OUTOFMEMORY;
    };
    let object = Pipeline {
        header: ObjectHeader::new(&PIPELINE_TABLE),
        // shortcut: VIctory uses a zero packet. A title interpreting packets without calling the table requires real GPU packet state.
        packet: [0; 8],
        _root: Retained::new(root),
    };
    let object = allocate(this, PIPELINE, pipeline_id, object);
    let dedupe = context(object).backend.dedupe_shaders();
    // A container crosses once: the first pipeline that uses it carries the bytes, later ones name it by its BLAKE3 (the native
    // side hashes the same way, `Pipelines::add_shader`). Hashing is done before the lock is taken.
    let hashes: Vec<Option<[u8; 32]>> =
        state.iter().map(|(k, d)| (dedupe && is_shader(*k)).then(|| *blake3::hash(d).as_bytes())).collect();
    publish_with(object, out, |defs| {
        let mut refs: Vec<ShaderRef> = Vec::new();
        let mut subobjects: Vec<Subobject<'_>> = Vec::with_capacity(state.len());
        let mut fresh: Vec<[u8; 32]> = Vec::new();
        let (mut sent, mut sent_bytes, mut reused, mut saved) = (0u64, 0u64, 0u64, 0u64);
        for ((kind, data), hash) in state.iter().zip(&hashes) {
            match hash {
                Some(h) if defs.shaders_seen.contains(h) || fresh.contains(h) => {
                    refs.push(ShaderRef { stage: *kind, hash: *h });
                    reused += 1;
                    saved += data.len() as u64;
                }
                Some(h) => {
                    fresh.push(*h);
                    subobjects.push(Subobject { kind: *kind, data: Blob::Typed(data) });
                    sent += 1;
                    sent_bytes += data.len() as u64;
                }
                None => subobjects.push(Subobject { kind: *kind, data: Blob::Typed(data) }),
            }
        }
        let call = CreatePipeline {
            kind,
            root_signature: id(root),
            shaders: Items::Typed(&refs),
            subobjects: Subobjects::Typed(&subobjects),
        };
        defs.pending.push(id(object), &call).map_err(|_| ())?;
        // Only now is the container on its way: a record that failed to be written must not make later ones depend on it.
        defs.shaders_seen.extend(fresh);
        SHADERS_SENT.fetch_add(sent, Ordering::Relaxed);
        SHADER_BYTES_SENT.fetch_add(sent_bytes, Ordering::Relaxed);
        SHADERS_REUSED.fetch_add(reused, Ordering::Relaxed);
        SHADER_BYTES_SAVED.fetch_add(saved, Ordering::Relaxed);
        Ok(())
    })
}

/// `D3D12_GRAPHICS_PIPELINE_STATE_DESC` as the PC has it (x64). The console's description is taken to be the same: its head
/// (root signature and five shader stages) is, as `GraphicsHead` and the old layer show; the rest is **not measured on the
/// console** (the recorded title makes no pipeline with this call: 84,244 pipelines were 2,742 compute and 81,502 from
/// streams, `docs/research/07`). A value that cannot be right makes the shim fall back to the head alone and say so.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct GraphicsDesc {
    head: GraphicsHead,
    stream_output: [u64; 4],
    blend: [u32; 82],
    sample_mask: u32,
    rasterizer: [u32; 11],
    depth_stencil: [u32; 13],
    input: InputLayout,
    strip_cut: u32,
    topology: u32,
    pub(crate) render_targets: u32,
    formats: [u32; 8],
    depth_format: u32,
    pub(crate) sample: [u32; 2],
    node_mask: u32,
    cached: [u64; 2],
    flags: u32,
}

const _: () = {
    assert!(std::mem::offset_of!(GraphicsDesc, stream_output) == 88);
    assert!(std::mem::offset_of!(GraphicsDesc, blend) == 120);
    assert!(std::mem::offset_of!(GraphicsDesc, sample_mask) == 448);
    assert!(std::mem::offset_of!(GraphicsDesc, rasterizer) == 452);
    assert!(std::mem::offset_of!(GraphicsDesc, depth_stencil) == 496);
    assert!(std::mem::offset_of!(GraphicsDesc, input) == 552);
    assert!(std::mem::offset_of!(GraphicsDesc, strip_cut) == 568);
    assert!(std::mem::offset_of!(GraphicsDesc, render_targets) == 576);
    assert!(std::mem::offset_of!(GraphicsDesc, formats) == 580);
    assert!(std::mem::offset_of!(GraphicsDesc, depth_format) == 612);
    assert!(std::mem::offset_of!(GraphicsDesc, sample) == 616);
    assert!(std::mem::offset_of!(GraphicsDesc, cached) == 632);
    assert!(std::mem::offset_of!(GraphicsDesc, flags) == 648);
};

/// True when `len` bytes at `p` can be read now (committed, not no-access or guard pages).
#[cfg(windows)]
fn readable(p: *const u8, len: usize) -> bool {
    #[repr(C)]
    struct Info {
        base: usize,
        allocation_base: usize,
        allocation_protect: u32,
        partition: u16,
        region: usize,
        state: u32,
        protect: u32,
        kind: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualQuery(address: *const u8, info: *mut Info, len: usize) -> usize;
    }
    let (mut at, end) = (p as usize, p as usize + len);
    while at < end {
        // SAFETY: a plain query; it only reads the address space's description.
        let info = unsafe {
            let mut info = std::mem::zeroed::<Info>();
            if VirtualQuery(at as *const u8, &mut info, size_of::<Info>()) == 0 {
                return false;
            }
            info
        };
        if info.state != 0x1000 || info.protect & 0x101 != 0 || info.protect == 0 {
            return false;
        }
        at = info.base + info.region;
    }
    true
}

#[cfg(not(windows))]
fn readable(p: *const u8, _: usize) -> bool {
    !p.is_null()
}

static PLAIN_PIPELINES: AtomicU64 = AtomicU64::new(0);

/// The state subobjects of a plain graphics description, in the form the stream path records (the bytes after the type word),
/// or why they were not taken. The values are checked against what a description can hold.
pub(crate) fn plain_state(d: &GraphicsDesc) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let bytes = |w: &[u32]| w.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    if d.render_targets > 8 {
        return Err(format!("NumRenderTargets {}", d.render_targets));
    }
    if d.topology > 4 {
        return Err(format!("PrimitiveTopologyType {}", d.topology));
    }
    if d.sample[0] == 0 || d.sample[0] > 16 {
        return Err(format!("SampleDesc.Count {}", d.sample[0]));
    }
    if d.rasterizer[0] > 3 || d.rasterizer[1] > 3 {
        return Err(format!("FillMode {} CullMode {}", d.rasterizer[0], d.rasterizer[1]));
    }
    if d.input.count > 256 || (d.input.count != 0 && d.input.elements.is_null()) {
        return Err(format!("InputLayout of {} elements at {:p}", d.input.count, d.input.elements));
    }
    let mut out = Vec::new();
    let mut blend = bytes(&d.blend);
    blend.extend_from_slice(&[0; 4]);
    out.push((subobject::BLEND, blend));
    out.push((subobject::SAMPLE_MASK, bytes(&[d.sample_mask])));
    out.push((subobject::RASTERIZER, bytes(&d.rasterizer)));
    out.push((subobject::DEPTH_STENCIL, bytes(&d.depth_stencil)));
    let layout = input_layout(d.input).map_err(|_| "the input layout".to_string())?;
    out.push((subobject::INPUT_LAYOUT, layout));
    out.push((subobject::STRIP_CUT, bytes(&[d.strip_cut])));
    out.push((subobject::TOPOLOGY, bytes(&[d.topology])));
    // The stream layout of `D3D12_RT_FORMAT_ARRAY`: the eight formats, then the count.
    let mut targets = d.formats.to_vec();
    targets.push(d.render_targets);
    out.push((subobject::RENDER_TARGETS, bytes(&targets)));
    out.push((subobject::DEPTH_FORMAT, bytes(&[d.depth_format])));
    out.push((subobject::SAMPLE_DESC, bytes(&d.sample)));
    Ok(out)
}

pub(crate) extern "system" fn graphics(
    this: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Pipeline);
    if let Err(hr) = validate(PIPELINE, iid, out) {
        return hr;
    }
    let Some(head) = read(desc) else {
        return invalid!();
    };
    let mut state = Vec::new();
    for (bytecode, stage) in head.shaders.into_iter().zip([
        subobject::VS,
        subobject::PS,
        subobject::DS,
        subobject::HS,
        subobject::GS,
    ]) {
        if let Err(hr) = bytecode.store(stage, &mut state) {
            return hr;
        }
    }
    // The state after the head: blend, rasteriser, depth and stencil, input layout, topology, targets, sample description.
    let n = PLAIN_PIPELINES.fetch_add(1, Ordering::Relaxed) + 1;
    if readable(desc.cast(), size_of::<GraphicsDesc>()) {
        let full = read(desc.cast::<GraphicsDesc>()).expect("not null");
        match plain_state(&full) {
            Ok(rest) => {
                if n <= 3 {
                    crate::log::shim_log!(
                        "tessera-shim: plain graphics pipeline {n}: {} targets {:?}, depth format {}, topology {}, cull {}, fill {}, depth {} write {} func {}, blend0 {} samples {}",
                        full.render_targets,
                        &full.formats[..full.render_targets as usize],
                        full.depth_format,
                        full.topology,
                        full.rasterizer[1],
                        full.rasterizer[0],
                        full.depth_stencil[0],
                        full.depth_stencil[1],
                        full.depth_stencil[2],
                        full.blend[2],
                        full.sample[0]
                    );
                }
                state.extend(rest);
            }
            Err(why) => {
                if n <= 20 {
                    crate::log::shim_log!("tessera-shim: plain graphics pipeline {n}: the state after the head does not look like a D3D12 description ({why}); the head alone is recorded");
                }
            }
        }
    } else if n <= 20 {
        crate::log::shim_log!("tessera-shim: plain graphics pipeline {n}: the description is shorter than {} bytes of readable memory; the head alone is recorded", size_of::<GraphicsDesc>());
    }
    make(this, PIPELINE_GRAPHICS_HEAD, head.root, state, out)
}

pub(crate) extern "system" fn compute(
    this: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Pipeline);
    if let Err(hr) = validate(PIPELINE, iid, out) {
        return hr;
    }
    let Some(desc) = read(desc) else {
        return invalid!();
    };
    let mut state = Vec::new();
    if let Err(hr) = desc.shader.store(subobject::CS, &mut state) {
        return hr;
    }
    make(this, PIPELINE_COMPUTE, desc.root, state, out)
}

pub(crate) extern "system" fn compute_x(
    this: This,
    desc: *const ComputeHead,
    count: u32,
    _: *const u8,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Pipeline);
    // shortcut: VIctory ignores the extensions. Console-specific shader options need their own fields.
    if count != 0 {
        crate::log::shim_log!("tessera-shim: compute pipeline has {count} unrecorded extensions");
    }
    compute(this, desc, iid, out)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct InputLayout {
    elements: *const InputElement,
    count: u32,
}

#[repr(C)]
struct InputElement {
    name: *const std::ffi::c_char,
    semantic_index: u32,
    format: u32,
    input_slot: u32,
    offset: u32,
    slot_class: u32,
    step: u32,
}

fn input_layout(layout: InputLayout) -> Result<Vec<u8>, HRESULT> {
    let mut data = layout.count.to_le_bytes().to_vec();
    let elements = slice(layout.elements, layout.count as usize);
    if elements.len() != layout.count as usize {
        return Err(invalid!());
    }
    for element in elements {
        if element.name.is_null() {
            return Err(invalid!());
        }
        // SAFETY: input elements contain caller-supplied null-terminated names.
        let name = unsafe { std::ffi::CStr::from_ptr(element.name) }.to_bytes();
        // The order of `tessera_proto::create::InputElementHeader`: the name length first.
        for word in [
            name.len() as u32,
            element.semantic_index,
            element.format,
            element.input_slot,
            element.offset,
            element.slot_class,
            element.step,
        ] {
            data.extend_from_slice(&word.to_le_bytes());
        }
        data.extend_from_slice(name);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    Ok(data)
}

fn stream_definition(desc: StreamDesc) -> Result<(This, PipelineState), HRESULT> {
    let mut bytes = slice(desc.data, desc.size);
    if bytes.len() != desc.size {
        return Err(invalid!());
    }
    let mut root = ptr::null();
    let mut state = Vec::new();
    while !bytes.is_empty() {
        let kind = u32::from_le_bytes(bytes.get(..4).ok_or_else(|| invalid!())?.try_into().unwrap());
        let size = match kind {
            1..=6 | 23..=24 | 12 | 19 => 24,
            0 | 17 => 16,
            7 | 15 => 40,
            8 => 336,
            10 => 48,
            11 => 56,
            21 => 64,
            22 => 32,
            9 | 13 | 14 | 16 | 18 | 20 => 8,
            _ => {
                // shortcut: unparsed tail is opaque and replay cannot apply an unknown subobject.
                state.push((subobject::UNPARSED_TAIL, bytes.to_vec()));
                break;
            }
        };
        let (entry, tail) = bytes.split_at_checked(size).ok_or_else(|| invalid!())?;
        match kind {
            0 => root = read(entry[8..].as_ptr().cast::<This>()).unwrap(),
            1..=6 | 23..=24 => read(entry[8..].as_ptr().cast::<Bytecode>())
                .unwrap()
                .store(kind, &mut state)?,
            12 => state.push((
                kind,
                input_layout(read(entry[8..].as_ptr().cast::<InputLayout>()).unwrap())?,
            )),
            // shortcut: these subobjects can contain additional pointers. They need field-specific capture before replay.
            7 | 19 | 22 => state.push((subobject::UNPARSED_TAIL, entry.to_vec())),
            _ => {
                let end = match kind {
                    9 | 13 | 14 | 16 | 18 | 20 => 8,
                    17 => 12,
                    _ => size,
                };
                state.push((kind, entry[4..end].to_vec()));
            }
        }
        bytes = tail;
    }
    Ok((root, state))
}

pub(crate) extern "system" fn stream(
    this: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    let _timed = crate::ledger::scope(crate::ledger::Cat::Pipeline);
    if let Err(hr) = validate(PIPELINE, iid, out) {
        return hr;
    }
    let Some(desc) = read(desc) else {
        return invalid!();
    };
    let (root, state) = match stream_definition(desc) {
        Ok(definition) => definition,
        Err(hr) => return hr,
    };
    make(this, PIPELINE_STREAM, root, state, out)
}

static PIPELINE_TABLE: Table = table(PIPELINE, false);

#[cfg(test)]
mod layout_tests {
    use super::*;

    /// The layout bytes follow `tessera_proto::create::InputElementHeader`, which the renderer decodes: the name length is the first word.
    #[test]
    fn input_layout_follows_the_recorders_header() {
        let name = c"POSITION";
        let els = [InputElement { name: name.as_ptr(), semantic_index: 1, format: 16, input_slot: 2, offset: 8, slot_class: 1, step: 3 }];
        let bytes = input_layout(InputLayout { elements: els.as_ptr(), count: 1 }).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[..4].try_into().unwrap()), 1);
        let h = tessera_proto::create::InputElementHeader::decode(&bytes[4..]).unwrap();
        assert_eq!(h, tessera_proto::create::InputElementHeader { name_len: 8, semantic_index: 1, format: 16, input_slot: 2, aligned_byte_offset: 8, slot_class: 1, step_rate: 3 });
        assert_eq!(&bytes[32..40], b"POSITION");
        assert_eq!(bytes.len(), 40);
    }
}
