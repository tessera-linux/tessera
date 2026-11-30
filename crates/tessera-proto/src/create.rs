//! Typed layouts of the object creation records (opcodes `0x0300` to `0x03ff`).
//!
//! The header's object is the new object's id (for `ReleaseObject`, the object that goes). Creation
//! records sit in the timeline. Objects that exist when the recording starts get their records before
//! the `CaptureStart` record, in id order within a kind.

use crate::calls::Call;
use crate::object::ObjectId;
use crate::pack::{ArgWriter, Blob, Field, Item, Items, Unpacker};
use crate::record::{Opcode, WriteError};

/// The kind of a [`CreatePipeline`]: created with `CreateGraphicsPipelineState`.
pub const PIPELINE_GRAPHICS_HEAD: u32 = 0;
/// The kind of a [`CreatePipeline`]: created with `CreateComputePipelineState` or the `X` form.
pub const PIPELINE_COMPUTE: u32 = 1;
/// The kind of a [`CreatePipeline`]: created from a stream of subobjects.
pub const PIPELINE_STREAM: u32 = 2;

/// How a resource got its memory ([`CreateResource::how`]).
pub mod how {
    /// `CreateCommittedResource` and its variants: memory of its own at `address`.
    pub const COMMITTED: u32 = 0;
    /// `CreatePlacedResource`: `heap` at `heap_offset`; `address` is where that is.
    pub const PLACED: u32 = 1;
    /// A resource at an address the title mapped (the `0x428` device method).
    pub const AT_ADDRESS: u32 = 2;
}

/// The numbers of pipeline stream subobject kinds, as VIctory reads them (`pipeline.rs` `subobject`).
pub mod subobject {
    /// A root signature pointer. The record keeps it in `root_signature`; no subobject is stored.
    pub const ROOT_SIGNATURE: u32 = 0;
    /// Vertex shader. Kept in `shaders`.
    pub const VS: u32 = 1;
    /// Pixel shader.
    pub const PS: u32 = 2;
    /// Domain shader.
    pub const DS: u32 = 3;
    /// Hull shader.
    pub const HS: u32 = 4;
    /// Geometry shader.
    pub const GS: u32 = 5;
    /// Compute shader.
    pub const CS: u32 = 6;
    /// Blend description (a `D3D12_BLEND_DESC`, 328 bytes after the type word).
    pub const BLEND: u32 = 8;
    /// Sample mask (4 bytes).
    pub const SAMPLE_MASK: u32 = 9;
    /// Rasterizer description.
    pub const RASTERIZER: u32 = 10;
    /// Depth and stencil description.
    pub const DEPTH_STENCIL: u32 = 11;
    /// Input layout, in the recorder's own form ([`super::InputElementHeader`]).
    pub const INPUT_LAYOUT: u32 = 12;
    /// Strip cut value.
    pub const STRIP_CUT: u32 = 13;
    /// Primitive topology type.
    pub const TOPOLOGY: u32 = 14;
    /// Render target formats.
    pub const RENDER_TARGETS: u32 = 15;
    /// Depth stencil format.
    pub const DEPTH_FORMAT: u32 = 16;
    /// Sample description.
    pub const SAMPLE_DESC: u32 = 17;
    /// Depth and stencil description with depth bounds.
    pub const DEPTH_STENCIL1: u32 = 21;
    /// Amplification shader (the console numbers it 23).
    pub const AS: u32 = 23;
    /// Mesh shader (the console numbers it 24).
    pub const MS: u32 = 24;
    /// Not a console number: the bytes of the stream from the first subobject whose size VIctory does
    /// not know to the end of the stream, stored raw (type words included).
    pub const UNPARSED_TAIL: u32 = 0xffff;
}

crate::fixed_calls! {
    /// `CreateCommandQueue` and `CreateCommandQueueX`.
    CreateQueue = CreateQueue {
        /// The list type the queue takes (0 direct, 2 compute, 3 copy).
        kind: u32,
        /// Priority.
        priority: u32,
        /// Flags.
        flags: u32,
        /// Node mask.
        nodes: u32,
        /// The console's pipe (0 for the plain call).
        pipe: u32,
        /// The console's queue index (0 for the plain call).
        queue: u32,
        /// 1 for the `X` form.
        extended: u32,
    }
    /// `CreateCommandAllocator`.
    CreateAllocator = CreateAllocator { kind: u32 }
    /// `CreateCommandList` and `CreateCommandListX`: the list type, the allocator and the pipeline it starts with.
    CreateList = CreateList { kind: u32, allocator: ObjectId, pipeline: ObjectId }
    /// `CreateHeap`: its memory lies at `address` in title memory.
    CreateHeap = CreateHeap {
        /// Size in bytes.
        size: u64,
        /// Heap type.
        heap_kind: u32,
        /// CPU page property.
        cpu_pages: u32,
        /// Memory pool.
        pool: u32,
        /// Creation node mask.
        creation_nodes: u32,
        /// Visible node mask.
        visible_nodes: u32,
        /// Alignment in bytes.
        alignment: u64,
        /// Heap flags.
        flags: u32,
        /// The first byte of the heap's memory.
        address: u64,
    }
    /// A resource. The description is the console's `D3D12_RESOURCE_DESC` (`resource.rs` `ResourceDesc`).
    /// For textures `layout` is `0x100 | swizzle mode`, 1 for linear, 0 for the library's choice; the
    /// replayer lays the texture out in memory with `victory-formats` from this and `address`.
    CreateResource = CreateResource {
        /// One of [`how`].
        how: u32,
        /// 0 unknown, 1 buffer, 2 1D, 3 2D, 4 3D texture.
        dimension: u32,
        /// Alignment in bytes.
        alignment: u64,
        /// Width (bytes for a buffer).
        width: u64,
        /// Height.
        height: u32,
        /// Depth or array size.
        depth_or_array_size: u32,
        /// Mip levels.
        mip_levels: u32,
        /// Format.
        format: u32,
        /// Sample count.
        sample_count: u32,
        /// Sample quality.
        sample_quality: u32,
        /// Texture layout field.
        layout: u32,
        /// Resource flags.
        flags: u32,
        /// Heap type (committed resources; for placed ones, the heap's).
        heap_kind: u32,
        /// Heap CPU page property.
        cpu_pages: u32,
        /// Heap memory pool.
        pool: u32,
        /// Heap flags.
        heap_flags: u32,
        /// The initial state (or layout).
        initial_state: u32,
        /// For placed resources, the heap; else null.
        heap: ObjectId,
        /// For placed resources, the offset in the heap.
        heap_offset: u64,
        /// The first byte of the resource in title memory.
        address: u64,
        /// Bytes the resource spans, as the recorder's host computed them (informational).
        size: u64,
        /// 1 when the clear value fields are set.
        clear_present: u32,
        /// The clear value: format, then four values as bits.
        clear: [u32; 5],
    }
    /// `CreateDescriptorHeap`. `slot_bytes` is the descriptor size VIctory uses: 32 for views, 16
    /// for samplers, 128 for render target and depth views.
    CreateDescriptorHeap = CreateDescriptorHeap {
        /// 0 views, 1 samplers, 2 render targets, 3 depth targets.
        kind: u32,
        /// Descriptors.
        count: u32,
        /// Flags (bit 0: shader visible).
        flags: u32,
        /// Node mask.
        nodes: u32,
        /// Bytes per descriptor.
        slot_bytes: u32,
        /// 1 when the title gave the memory (a placed heap).
        placed: u32,
        /// The first descriptor's address: also the handle of descriptor 0.
        start: u64,
    }
    /// `CreateQueryHeap`.
    CreateQueryHeap = CreateQueryHeap { kind: u32, count: u32, nodes: u32 }
    /// `CreateFence`. `address` is where the title may read the value, 0 when unknown.
    CreateFence = CreateFence { initial: u64, flags: u32, address: u64 }
    /// `RegisterPagePoolX`: pages the title maps into tiled resources by page index.
    RegisterPagePool = RegisterPagePool { handle: u64, address: u64, pages: u32 }
    /// `UnregisterPagePoolX`.
    UnregisterPagePool = UnregisterPagePool { handle: u64 }
    /// The object named in the header was released for the last time.
    ReleaseObject = ReleaseObject {}
}

/// `CreateRootSignature`: the byte count, then the blob the title passed (the standard serialized form).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreateRootSignature<'a> {
    /// The serialized root signature.
    pub blob: Blob<'a>,
}

impl<'a> Call<'a> for CreateRootSignature<'a> {
    const OPCODE: Opcode = Opcode::CreateRootSignature;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u64(self.blob.len() as u64)?;
        self.blob.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let n = usize::try_from(r.u64()?).ok()?;
        let blob = Blob::read(&mut r, n)?;
        r.finish()?;
        Some(CreateRootSignature { blob })
    }
}

crate::item!(
    /// One argument description of a command signature: the type and up to three fields.
    ArgDesc, 2, { fields: [u32; 4] }
);

/// `CreateCommandSignature`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreateCommandSignature<'a> {
    /// Bytes between two commands in the argument buffer.
    pub stride: u32,
    /// The root signature the arguments set, or null.
    pub root_signature: ObjectId,
    /// The arguments of one command.
    pub arguments: Items<'a, ArgDesc>,
}

impl<'a> Call<'a> for CreateCommandSignature<'a> {
    const OPCODE: Opcode = Opcode::CreateCommandSignature;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.stride)?;
        self.root_signature.put(w)?;
        w.u64(self.arguments.len() as u64)?;
        self.arguments.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let stride = r.u32()?;
        let root_signature = ObjectId::get(&mut r)?;
        let n = usize::try_from(r.u64()?).ok()?;
        let arguments = Items::read(&mut r, n)?;
        r.finish()?;
        Some(CreateCommandSignature { stride, root_signature, arguments })
    }
    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        self.root_signature.visit(f);
    }
}

/// A shader container a pipeline uses: its stage (a [`subobject`] number) and the BLAKE3 of its bytes.
/// The bytes are in a Shaders chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaderRef {
    /// The stage, as a [`subobject`] kind (1 to 6, 23, 24).
    pub stage: u32,
    /// BLAKE3 of the container.
    pub hash: [u8; 32],
}

impl Item for ShaderRef {
    const WORDS: usize = 5;
    fn put(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u64(u64::from(self.stage))?;
        for c in self.hash.as_chunks::<8>().0 {
            w.u64(u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))?;
        }
        Ok(())
    }
    fn get(r: &mut Unpacker<'_>) -> Option<Self> {
        let stage = u32::try_from(r.u64()?).ok()?;
        let mut hash = [0u8; 32];
        for c in hash.as_chunks_mut::<8>().0.iter_mut() {
            c.copy_from_slice(&r.u64()?.to_le_bytes());
        }
        Some(ShaderRef { stage, hash })
    }
    fn sample(seed: u32) -> Self {
        ShaderRef { stage: 1 + seed % 6, hash: [seed as u8; 32] }
    }
}

/// One pipeline stream subobject: its kind and the bytes after the type word.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Subobject<'a> {
    /// A [`subobject`] kind.
    pub kind: u32,
    /// The data.
    pub data: Blob<'a>,
}

/// The subobjects of a pipeline: typed values to encode, or the words as read.
#[derive(Clone, Copy, Debug)]
pub enum Subobjects<'a> {
    /// Values to encode.
    Typed(&'a [Subobject<'a>]),
    /// Encoded: `count` subobjects, each a word `(kind, byte length)` then the data padded to words.
    Wire {
        /// The words.
        words: &'a [u64],
        /// How many subobjects.
        count: usize,
    },
}

impl PartialEq for Subobjects<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl<'a> Subobjects<'a> {
    /// How many subobjects.
    pub fn len(&self) -> usize {
        match self {
            Subobjects::Typed(s) => s.len(),
            Subobjects::Wire { count, .. } => *count,
        }
    }

    /// True for none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The subobjects in order; `None` where the encoding is damaged.
    pub fn iter(&self) -> impl Iterator<Item = Option<Subobject<'a>>> + '_ {
        let mut rest: &'a [u64] = match self {
            Subobjects::Wire { words, .. } => words,
            Subobjects::Typed(_) => &[],
        };
        (0..self.len()).map(move |i| match self {
            Subobjects::Typed(s) => s.get(i).copied(),
            Subobjects::Wire { .. } => {
                let (&head, tail) = rest.split_first()?;
                let (kind, len) = (head as u32, (head >> 32) as usize);
                let n = Blob::words_for(len);
                let data = tail.get(..n)?;
                rest = &tail[n..];
                Some(Subobject { kind, data: Blob::Wire { words: data, len } })
            }
        })
    }

    fn put_all(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        match self {
            Subobjects::Typed(s) => {
                for o in s.iter() {
                    w.u32(o.kind)?;
                    w.u32(o.data.len() as u32)?;
                    o.data.put_all(w)?;
                }
                Ok(())
            }
            Subobjects::Wire { words, .. } => w.words(words),
        }
    }
}

/// `CreateGraphicsPipelineState`, `CreateComputePipelineState` (and `X`), `CreatePipelineState`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreatePipeline<'a> {
    /// A `PIPELINE_*` kind.
    pub kind: u32,
    /// The root signature, or null.
    pub root_signature: ObjectId,
    /// The shader containers, one per stage in use.
    pub shaders: Items<'a, ShaderRef>,
    /// The state subobjects other than shaders and the root signature.
    pub subobjects: Subobjects<'a>,
}

impl<'a> Call<'a> for CreatePipeline<'a> {
    const OPCODE: Opcode = Opcode::CreatePipeline;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.kind)?;
        self.root_signature.put(w)?;
        w.u32(self.shaders.len() as u32)?;
        w.u32(self.subobjects.len() as u32)?;
        self.shaders.put_all(w)?;
        self.subobjects.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let kind = r.u32()?;
        let root_signature = ObjectId::get(&mut r)?;
        let ns = r.u32()? as usize;
        let no = r.u32()? as usize;
        let shaders = Items::read(&mut r, ns)?;
        let rest = r.words(args.len().checked_sub(2 + ns * ShaderRef::WORDS)?)?;
        let subobjects = Subobjects::Wire { words: rest, count: no };
        let mut used = 0usize;
        for o in subobjects.iter() {
            used += 1 + Blob::words_for(o?.data.len());
        }
        if used != rest.len() {
            return None;
        }
        Some(CreatePipeline { kind, root_signature, shaders, subobjects })
    }
    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        self.root_signature.visit(f);
    }
}

/// The fixed part of one element of the input layout subobject ([`subobject::INPUT_LAYOUT`]). The
/// subobject data is a `u32` element count, then per element these seven `u32`s followed by the
/// semantic name's bytes padded with zero to a multiple of 4. All little endian.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputElementHeader {
    /// Bytes of the name that follow.
    pub name_len: u32,
    /// Semantic index.
    pub semantic_index: u32,
    /// Format (the console's number).
    pub format: u32,
    /// Input slot.
    pub input_slot: u32,
    /// Offset in the vertex, or `0xffffffff` for after the previous element.
    pub aligned_byte_offset: u32,
    /// 0 per vertex, 1 per instance.
    pub slot_class: u32,
    /// Instances per step.
    pub step_rate: u32,
}

impl InputElementHeader {
    /// Bytes of an encoded header.
    pub const BYTES: usize = 28;

    /// The encoded header.
    pub fn encode(&self) -> [u8; 28] {
        let mut out = [0u8; 28];
        let v = [
            self.name_len,
            self.semantic_index,
            self.format,
            self.input_slot,
            self.aligned_byte_offset,
            self.slot_class,
            self.step_rate,
        ];
        for (c, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(v) {
            c.copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    /// Reads a header from the front of `b`.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..28)?;
        let u = |i: usize| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
        Some(InputElementHeader {
            name_len: u(0),
            semantic_index: u(1),
            format: u(2),
            input_slot: u(3),
            aligned_byte_offset: u(4),
            slot_class: u(5),
            step_rate: u(6),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::ObjectKind;

    fn encode<'a, C: Call<'a>>(c: &C, buf: &'a mut [u64; 128]) -> usize {
        let mut w = ArgWriter::new(buf);
        c.encode(&mut w).unwrap();
        w.finish()
    }

    #[test]
    fn root_signature_and_command_signature() {
        let mut buf = [0u64; 128];
        let c = CreateRootSignature { blob: Blob::Typed(b"DXBC-not-really") };
        let n = encode(&c, &mut buf);
        assert_eq!(CreateRootSignature::decode(&buf[..n]), Some(c));
        let args = [ArgDesc { fields: [1, 2, 3, 4] }, ArgDesc { fields: [5, 0, 0, 0] }];
        let rs = ObjectId::new(ObjectKind::RootSignature, 1).unwrap();
        let c = CreateCommandSignature { stride: 36, root_signature: rs, arguments: Items::Typed(&args) };
        let n = encode(&c, &mut buf);
        assert_eq!(CreateCommandSignature::decode(&buf[..n]), Some(c));
        let mut seen = 0;
        c.objects(&mut |_| seen += 1);
        assert_eq!(seen, 1);
    }

    #[test]
    fn pipeline_with_subobjects() {
        let shaders = [ShaderRef { stage: subobject::VS, hash: [1; 32] }, ShaderRef { stage: subobject::PS, hash: [2; 32] }];
        let blend = [7u8; 13];
        let subs = [
            Subobject { kind: subobject::BLEND, data: Blob::Typed(&blend) },
            Subobject { kind: subobject::SAMPLE_MASK, data: Blob::Typed(&[0xff, 0xff, 0xff, 0xff]) },
            Subobject { kind: subobject::RENDER_TARGETS, data: Blob::Typed(&[]) },
        ];
        let c = CreatePipeline {
            kind: PIPELINE_STREAM,
            root_signature: ObjectId::new(ObjectKind::RootSignature, 2).unwrap(),
            shaders: Items::Typed(&shaders),
            subobjects: Subobjects::Typed(&subs),
        };
        let mut buf = [0u64; 128];
        let n = encode(&c, &mut buf);
        let got = CreatePipeline::decode(&buf[..n]).unwrap();
        assert_eq!(got, c);
        assert_eq!(got.subobjects.iter().flatten().count(), 3);
        assert!(CreatePipeline::decode(&buf[..n - 1]).is_none());
        let none = CreatePipeline { kind: PIPELINE_COMPUTE, root_signature: ObjectId::NULL, shaders: Items::Typed(&shaders[..1]), subobjects: Subobjects::Typed(&[]) };
        let n = encode(&none, &mut buf);
        assert_eq!(CreatePipeline::decode(&buf[..n]), Some(none));
    }

    #[test]
    fn input_element_header() {
        let h = InputElementHeader { name_len: 8, semantic_index: 1, format: 40, input_slot: 2, aligned_byte_offset: u32::MAX, slot_class: 1, step_rate: 3 };
        assert_eq!(InputElementHeader::decode(&h.encode()), Some(h));
        assert_eq!(InputElementHeader::decode(&[0; 27]), None);
    }
}
