//! Typed argument layouts of the command-list records (opcodes `0x0010` to `0x00ff`).
//!
//! Every struct here is the argument part of one record; the header carries the opcode and the list's
//! object id. The layout of a struct is its fields in order, packed by the rules of [`crate::pack`]:
//! two 32-bit values share a word, a 64-bit value and an array start a new word. `docs/trace-format.md`
//! section 7 lists what each argument means and where VIctory has it.
//!
//! Conventions:
//!
//! - An object argument is an [`ObjectId`]; a null pointer is [`ObjectId::NULL`].
//! - An address is a title address, stored as the title passed it.
//! - A pointer argument is stored by value: a viewport array is its count then its viewports, a
//!   pointer that may be null is a `present` flag then the value (the value is always there, zeroed,
//!   when the flag is 0, so the record keeps one length).
//! - A descriptor handle that names a view in a descriptor heap (the table of a root descriptor table)
//!   is the handle as the title passed it: the heap address plus index times slot size.
//! - A render target or depth view is not a handle: it is copied into the record as an [`RtvView`],
//!   because the title may write the slot again after the call.

use crate::object::ObjectId;
use crate::pack::{ArgWriter, Blob, Field, Item, Items, Unpacker, Words32};
use crate::record::{Opcode, WriteError};

/// A call with a typed layout.
pub trait Call<'a>: Sized {
    /// The opcode that carries this call.
    const OPCODE: Opcode;

    /// Appends the argument words.
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError>;

    /// Reads the arguments back. Returns `None` when `args` has the wrong length or holds a value
    /// that cannot be valid.
    fn decode(args: &'a [u64]) -> Option<Self>;

    /// Calls `f` with every object id the arguments name.
    fn objects(&self, _f: &mut dyn FnMut(ObjectId)) {}
}

/// Declares a call whose arguments are plain fields.
#[macro_export]
macro_rules! fixed_calls {
    ($($(#[$m:meta])* $name:ident = $op:ident { $($(#[$fm:meta])* $f:ident : $t:ty),* $(,)? })*) => {
        $(
            $(#[$m])*
            #[derive(Clone, Copy, Debug, PartialEq)]
            pub struct $name { $($(#[$fm])* pub $f: $t),* }

            impl<'a> $crate::calls::Call<'a> for $name {
                const OPCODE: $crate::record::Opcode = $crate::record::Opcode::$op;
                fn encode(&self, w: &mut $crate::pack::ArgWriter<'_>) -> Result<(), $crate::record::WriteError> {
                    $($crate::pack::Field::put(&self.$f, w)?;)*
                    w.flush();
                    Ok(())
                }
                fn decode(args: &'a [u64]) -> Option<Self> {
                    #[allow(unused_mut)]
                    let mut r = $crate::pack::Unpacker::new(args);
                    $(let $f = <$t as $crate::pack::Field>::get(&mut r)?;)*
                    r.finish()?;
                    Some($name { $($f),* })
                }
                fn objects(&self, f: &mut dyn FnMut($crate::object::ObjectId)) {
                    $($crate::pack::Field::visit(&self.$f, f);)*
                    let _ = f;
                }
            }

            impl $name {
                /// A value made from `seed`, for tests and the synthetic trace.
                #[doc(hidden)]
                pub fn sample(seed: u32) -> Self {
                    let _ = seed;
                    #[allow(unused_mut)]
                    let mut n = 0u32;
                    $(let $f = <$t as $crate::pack::Field>::sample(seed.wrapping_add({ n += 1; n }));)*
                    let _ = n;
                    $name { $($f),* }
                }
            }
        )*

        #[cfg(test)]
        mod fixed_round_trips {
            use super::*;
            use $crate::calls::Call;

            fn round<C: for<'x> Call<'x> + PartialEq + core::fmt::Debug>(c: C) {
                let mut buf = [0u64; $crate::calls::MAX_FIXED_WORDS];
                let mut w = $crate::pack::ArgWriter::new(&mut buf);
                c.encode(&mut w).unwrap();
                let n = w.finish();
                assert_eq!(C::decode(&buf[..n]), Some(c), "{}", core::any::type_name::<C>());
                if n > 0 {
                    assert_eq!(C::decode(&buf[..n - 1]), None, "short {}", core::any::type_name::<C>());
                }
                assert_eq!(C::decode(&buf[..n + 1]), None, "long {}", core::any::type_name::<C>());
            }

            #[test]
            fn every_fixed_call_round_trips() {
                $(round($name::sample(7));)*
            }
        }
    };
}

/// The most words a fixed call takes (a scratch size for tests and tools).
pub const MAX_FIXED_WORDS: usize = 64;

/// The most vertex buffer slots one call can bind: the interface has 32.
pub const MAX_VERTEX_BUFFERS: usize = 32;

/// The most render targets one call can bind.
pub const MAX_RENDER_TARGETS: usize = 8;

fixed_calls! {
    /// `Close`: the recording ends.
    Close = Close {}
    /// `Reset`: a new recording begins on the list; the allocator and the pipeline it starts with.
    Reset = Reset { allocator: ObjectId, pipeline: ObjectId }
    /// `ResetX`: as `Reset`, with the console's flags.
    ResetX = ResetX { allocator: ObjectId, pipeline: ObjectId, flags: u32 }
    /// `DrawInstanced`.
    DrawInstanced = DrawInstanced {
        /// Vertices drawn per instance.
        vertex_count_per_instance: u32,
        /// Instances drawn.
        instance_count: u32,
        /// First vertex.
        start_vertex: u32,
        /// First instance.
        start_instance: u32,
    }
    /// `DrawIndexedInstanced`.
    DrawIndexedInstanced = DrawIndexedInstanced {
        /// Indices drawn per instance.
        index_count_per_instance: u32,
        /// Instances drawn.
        instance_count: u32,
        /// First index.
        start_index: u32,
        /// Value added to each index.
        base_vertex: i32,
        /// First instance.
        start_instance: u32,
    }
    /// `Dispatch`.
    Dispatch = Dispatch { x: u32, y: u32, z: u32 }
    /// `DispatchX`: with the console's flags.
    DispatchX = DispatchX { x: u32, y: u32, z: u32, flags: u32 }
    /// `DispatchMesh`.
    DispatchMesh = DispatchMesh { x: u32, y: u32, z: u32 }
    /// `DispatchMeshX`: as VIctory reads it, a group count, flags, an indirect arguments address
    /// and a payload address.
    DispatchMeshX = DispatchMeshX { x: u32, flags: u64, indirect: u64, payload: u64 }
    /// `CopyBufferRegion`.
    CopyBufferRegion = CopyBufferRegion {
        /// Destination buffer.
        dst: ObjectId,
        /// Source buffer.
        src: ObjectId,
        /// Destination offset in bytes.
        dst_offset: u64,
        /// Source offset in bytes.
        src_offset: u64,
        /// Bytes copied.
        len: u64,
    }
    /// `CopyResource`.
    CopyResource = CopyResource { dst: ObjectId, src: ObjectId }
    /// `CopyResourceX`: with the console's flags.
    CopyResourceX = CopyResourceX { dst: ObjectId, src: ObjectId, flags: u32 }
    /// `ResolveSubresource`.
    ResolveSubresource = ResolveSubresource {
        /// Destination resource.
        dst: ObjectId,
        /// Source resource.
        src: ObjectId,
        /// Destination subresource.
        dst_subresource: u32,
        /// Source subresource.
        src_subresource: u32,
        /// The format the resolve is done in.
        format: u32,
    }
    /// `IASetPrimitiveTopology`.
    IASetPrimitiveTopology = IASetPrimitiveTopology { topology: u32 }
    /// `OMSetBlendFactor`. A zero `present` records a null pointer, which selects the default of four ones.
    OMSetBlendFactor = OMSetBlendFactor { present: u32, factor: [f32; 4] }
    /// `OMSetStencilRef`.
    OMSetStencilRef = OMSetStencilRef { value: u32 }
    /// `SetPipelineState`.
    SetPipelineState = SetPipelineState { pipeline: ObjectId }
    /// `BeginQuery`.
    BeginQuery = BeginQuery { heap: ObjectId, kind: u32, index: u32 }
    /// `EndQuery`.
    EndQuery = EndQuery { heap: ObjectId, kind: u32, index: u32 }
    /// `ResolveQueryData`.
    ResolveQueryData = ResolveQueryData {
        /// The query heap.
        heap: ObjectId,
        /// The query type.
        kind: u32,
        /// First query.
        first: u32,
        /// How many queries.
        count: u32,
        /// Destination buffer.
        dst: ObjectId,
        /// Destination offset in bytes.
        dst_offset: u64,
    }
    /// `SetComputeRootSignature`. VIctory ignores this call, so a recorder has to add its own hook.
    SetComputeRootSignature = SetComputeRootSignature { root_signature: ObjectId }
    /// `SetGraphicsRootSignature`. Same remark.
    SetGraphicsRootSignature = SetGraphicsRootSignature { root_signature: ObjectId }
    /// `SetComputeRootDescriptorTable`: the handle is an address inside a descriptor heap.
    SetComputeRootDescriptorTable = SetComputeRootDescriptorTable { slot: u32, handle: u64 }
    /// `SetGraphicsRootDescriptorTable`.
    SetGraphicsRootDescriptorTable = SetGraphicsRootDescriptorTable { slot: u32, handle: u64 }
    /// `SetComputeRoot32BitConstant`.
    SetComputeRoot32BitConstant = SetComputeRoot32BitConstant { slot: u32, value: u32, offset: u32 }
    /// `SetGraphicsRoot32BitConstant`.
    SetGraphicsRoot32BitConstant = SetGraphicsRoot32BitConstant { slot: u32, value: u32, offset: u32 }
    /// `SetComputeRootConstantBufferView`.
    SetComputeRootConstantBufferView = SetComputeRootConstantBufferView { slot: u32, address: u64 }
    /// `SetGraphicsRootConstantBufferView`.
    SetGraphicsRootConstantBufferView = SetGraphicsRootConstantBufferView { slot: u32, address: u64 }
    /// `SetComputeRootShaderResourceView`.
    SetComputeRootShaderResourceView = SetComputeRootShaderResourceView { slot: u32, address: u64 }
    /// `SetGraphicsRootShaderResourceView`.
    SetGraphicsRootShaderResourceView = SetGraphicsRootShaderResourceView { slot: u32, address: u64 }
    /// `SetComputeRootUnorderedAccessView`.
    SetComputeRootUnorderedAccessView = SetComputeRootUnorderedAccessView { slot: u32, address: u64 }
    /// `SetGraphicsRootUnorderedAccessView`.
    SetGraphicsRootUnorderedAccessView = SetGraphicsRootUnorderedAccessView { slot: u32, address: u64 }
    /// `IASetIndexBuffer`; `present` 0 unbinds.
    IASetIndexBuffer = IASetIndexBuffer {
        /// 0 when the view pointer was null.
        present: u32,
        /// The address of the first index.
        address: u64,
        /// Size in bytes.
        size: u32,
        /// The index format.
        format: u32,
    }
    /// `ExecuteIndirect`.
    ExecuteIndirect = ExecuteIndirect {
        /// The command signature.
        signature: ObjectId,
        /// The most commands.
        max_count: u32,
        /// The buffer of arguments.
        arguments: ObjectId,
        /// The buffer holding the count, or null.
        count: ObjectId,
        /// Offset in the argument buffer.
        arg_offset: u64,
        /// Offset in the count buffer.
        count_offset: u64,
    }
    /// `CopyMemoryToMemoryX`: a copy between title addresses.
    CopyMemoryToMemoryX = CopyMemoryToMemoryX { dst: u64, src: u64, len: u64, flags: u32 }
    /// `OMSetDepthBoundsX`.
    OMSetDepthBoundsX = OMSetDepthBoundsX { min: f32, max: f32 }
    /// `Write32BitValueBottomOfPipeX`: a write when the work before it is done.
    Write32BitValueBottomOfPipeX = Write32BitValueBottomOfPipeX { address: u64, value: u32, flush: u32, flags: u32 }
    /// `Write64BitValueBottomOfPipeX`.
    Write64BitValueBottomOfPipeX = Write64BitValueBottomOfPipeX { address: u64, value: u64, flush: u32, flags: u32 }
    /// `Wait32BitValueX`: the list waits for a memory value.
    Wait32BitValueX = Wait32BitValueX { address: u64, comparison: u32, reference: u64 }
    /// `Wait64BitValueX`.
    Wait64BitValueX = Wait64BitValueX { address: u64, comparison: u32, reference: u64 }
    /// `SetPixelShaderDepthForceZOrderX`. VIctory ignores this call.
    SetPixelShaderDepthForceZOrderX = SetPixelShaderDepthForceZOrderX { value: u32 }
    /// `DriverHintX`.
    DriverHintX = DriverHintX { feature: u64, value: u64 }
    /// `RSSetShadingRate`; `combiners_present` 0 means the pointer was null.
    RSSetShadingRate = RSSetShadingRate { rate: u32, combiners_present: u32, combiner0: u32, combiner1: u32 }
    /// `SyncTopOfPipeX`.
    SyncTopOfPipeX = SyncTopOfPipeX { flags: u32, control: u32, address: u64, size: u64 }
    /// `SyncBottomOfPipeX`.
    SyncBottomOfPipeX = SyncBottomOfPipeX { flags: u32, control: u32, address: u64, size: u64 }
    /// `OMSetSampleMaskX`: 16 bits per pixel of a 2x2 quad (`docs/knowledge/04-the-title.md`, section 5).
    /// VIctory ignores this call.
    OMSetSampleMaskX = OMSetSampleMaskX { mask: u64 }
    /// `AllocateFromCommandAllocatorX`: memory the list reads when it runs. `address` is what the
    /// call returned; the title writes into it after the call.
    AllocateFromCommandAllocatorX = AllocateFromCommandAllocatorX { size: u64, alignment: u64, address: u64 }
    /// A slot of the list table that VIctory leaves empty was called (`slot_offset` is the byte offset
    /// in the table, `arguments` the count the layout table gives, object pointer included).
    Unimplemented = Unimplemented { slot_offset: u32, arguments: u32 }
}

crate::item!(
    /// A viewport.
    Viewport, 3, { x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32 }
);

crate::item!(
    /// A rectangle.
    Rect, 2, { left: i32, top: i32, right: i32, bottom: i32 }
);

crate::item!(
    /// One resource barrier. `kind` 0 is a transition (`a` the resource, `b` the subresource,
    /// `before` and `after` the states), 1 an aliasing barrier (`a` before, `b` after, both
    /// resources), 2 an unordered access barrier (`a` the resource, or null for all).
    ResourceBarrierDesc, 3, { kind: u32, flags: u32, a: ObjectId, b: u32, before: u32, after: u32 }
);

crate::item!(
    /// A render target or depth view as the title wrote it with `CreateRenderTargetView` or
    /// `CreateDepthStencilView`: the resource, whether a description was given, and the six words of it.
    RtvView, 4, { resource: ObjectId, described: u32, desc: [u32; 6] }
);

crate::item!(
    /// A texture copy location: a resource and either a subresource index (`kind` 0, in
    /// `offset_or_subresource`) or a placed footprint (`kind` 1).
    CopyLocation, 5, {
        resource: ObjectId, kind: u32, offset_or_subresource: u64,
        format: u32, width: u32, height: u32, depth: u32, row_pitch: u32
    }
);

crate::item!(
    /// A source box of a texture copy.
    CopyBox, 3, { left: u32, top: u32, front: u32, right: u32, bottom: u32, back: u32 }
);

/// `RSSetViewports`: the count, then the viewports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RSSetViewports<'a> {
    /// The viewports.
    pub viewports: Items<'a, Viewport>,
}

impl<'a> Call<'a> for RSSetViewports<'a> {
    const OPCODE: Opcode = Opcode::RSSetViewports;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.viewports.len() as u32)?;
        self.viewports.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let n = r.u32()? as usize;
        let viewports = Items::read(&mut r, n)?;
        r.finish()?;
        Some(RSSetViewports { viewports })
    }
}

/// `RSSetScissorRects`: the count, then the rectangles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RSSetScissorRects<'a> {
    /// The rectangles.
    pub rects: Items<'a, Rect>,
}

impl<'a> Call<'a> for RSSetScissorRects<'a> {
    const OPCODE: Opcode = Opcode::RSSetScissorRects;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.rects.len() as u32)?;
        self.rects.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let n = r.u32()? as usize;
        let rects = Items::read(&mut r, n)?;
        r.finish()?;
        Some(RSSetScissorRects { rects })
    }
}

/// `ResourceBarrier`: the count, then the barriers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResourceBarrier<'a> {
    /// The barriers.
    pub barriers: Items<'a, ResourceBarrierDesc>,
}

impl<'a> Call<'a> for ResourceBarrier<'a> {
    const OPCODE: Opcode = Opcode::ResourceBarrier;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.barriers.len() as u32)?;
        self.barriers.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let n = r.u32()? as usize;
        let barriers = Items::read(&mut r, n)?;
        r.finish()?;
        Some(ResourceBarrier { barriers })
    }
    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        for b in self.barriers.iter() {
            // Aliasing barriers name two resources; the others one and a subresource index.
            if !b.a.is_null() {
                f(b.a);
            }
            if b.kind == 1 && b.b != 0 {
                f(ObjectId(b.b));
            }
        }
    }
}

/// `SetDescriptorHeaps`: a count word, then one word per heap id. The interface allows two heaps, one
/// of views and one of samplers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetDescriptorHeaps {
    /// How many entries of `heaps` are in use (0 to 2).
    pub count: u32,
    /// The heap ids.
    pub heaps: [ObjectId; 2],
}

impl Call<'_> for SetDescriptorHeaps {
    const OPCODE: Opcode = Opcode::SetDescriptorHeaps;

    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        let n = (self.count as usize).min(2);
        w.u64(n as u64)?;
        for h in &self.heaps[..n] {
            w.u64(u64::from(h.0))?;
        }
        Ok(())
    }

    fn decode(args: &[u64]) -> Option<Self> {
        let (&count, ids) = args.split_first()?;
        if count > 2 || ids.len() != count as usize {
            return None;
        }
        let mut heaps = [ObjectId::NULL; 2];
        for (slot, &w) in heaps.iter_mut().zip(ids) {
            *slot = ObjectId(u32::try_from(w).ok()?);
        }
        Some(SetDescriptorHeaps { count: count as u32, heaps })
    }

    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        for h in &self.heaps[..(self.count as usize).min(2)] {
            h.visit(f);
        }
    }
}

/// One vertex buffer binding: two words in the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct VertexBufferView {
    /// The title address of the first byte.
    pub address: u64,
    /// The size in bytes.
    pub size: u32,
    /// The stride of one vertex in bytes.
    pub stride: u32,
}

/// `IASetVertexBuffers`: a word with the start slot and the view count, then two words per view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IASetVertexBuffers {
    /// The first slot bound.
    pub start_slot: u32,
    /// How many entries of `views` are in use (0 to [`MAX_VERTEX_BUFFERS`]).
    pub count: u32,
    /// The views.
    pub views: [VertexBufferView; MAX_VERTEX_BUFFERS],
}

impl Call<'_> for IASetVertexBuffers {
    const OPCODE: Opcode = Opcode::IASetVertexBuffers;

    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        let n = (self.count as usize).min(MAX_VERTEX_BUFFERS);
        w.u32(self.start_slot)?;
        w.u32(n as u32)?;
        for v in &self.views[..n] {
            w.u64(v.address)?;
            w.u32(v.size)?;
            w.u32(v.stride)?;
        }
        Ok(())
    }

    fn decode(args: &[u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let start_slot = r.u32()?;
        let count = r.u32()?;
        if count as usize > MAX_VERTEX_BUFFERS {
            return None;
        }
        let mut views = [VertexBufferView::default(); MAX_VERTEX_BUFFERS];
        for view in views.iter_mut().take(count as usize) {
            let address = r.u64()?;
            let size = r.u32()?;
            let stride = r.u32()?;
            *view = VertexBufferView { address, size, stride };
        }
        r.finish()?;
        Some(IASetVertexBuffers { start_slot, count, views })
    }
}

macro_rules! root_constants {
    ($($name:ident = $op:ident, $doc:literal;)*) => {$(
        #[doc = $doc]
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct $name<'a> {
            /// The root parameter index.
            pub slot: u32,
            /// The offset in 32-bit values into the parameter.
            pub offset: u32,
            /// The values.
            pub values: Words32<'a>,
        }

        impl<'a> Call<'a> for $name<'a> {
            const OPCODE: Opcode = Opcode::$op;
            fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
                w.u32(self.slot)?;
                w.u32(self.offset)?;
                w.u32(self.values.len() as u32)?;
                self.values.put_all(w)
            }
            fn decode(args: &'a [u64]) -> Option<Self> {
                let mut r = Unpacker::new(args);
                let slot = r.u32()?;
                let offset = r.u32()?;
                let n = r.u32()? as usize;
                let values = Words32::read(&mut r, n)?;
                r.finish()?;
                Some($name { slot, offset, values })
            }
        }
    )*};
}

root_constants! {
    SetComputeRoot32BitConstants = SetComputeRoot32BitConstants, "`SetComputeRoot32BitConstants`: slot, offset, count, then the values two to a word.";
    SetGraphicsRoot32BitConstants = SetGraphicsRoot32BitConstants, "`SetGraphicsRoot32BitConstants`.";
}

/// `OMSetRenderTargets`: how many targets, whether there is a depth view, a bit mask of which targets
/// are not null, then one [`RtvView`] per set bit and one for the depth view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OMSetRenderTargets<'a> {
    /// The target count the title passed (0 to [`MAX_RENDER_TARGETS`]).
    pub count: u32,
    /// 1 when a depth view follows the targets.
    pub depth_present: u32,
    /// Bit `i` set: target `i` is not null.
    pub present_mask: u32,
    /// The views: set bits of `present_mask` in order, then the depth view.
    pub views: Items<'a, RtvView>,
}

impl<'a> Call<'a> for OMSetRenderTargets<'a> {
    const OPCODE: Opcode = Opcode::OMSetRenderTargets;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.count)?;
        w.u32(self.depth_present)?;
        w.u32(self.present_mask)?;
        self.views.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let count = r.u32()?;
        let depth_present = r.u32()?;
        let present_mask = r.u32()?;
        if count as usize > MAX_RENDER_TARGETS || depth_present > 1 {
            return None;
        }
        if present_mask >> count != 0 {
            return None;
        }
        let n = present_mask.count_ones() as usize + depth_present as usize;
        let views = Items::read(&mut r, n)?;
        r.finish()?;
        Some(OMSetRenderTargets { count, depth_present, present_mask, views })
    }
    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        self.views.visit(f);
    }
}

/// `ClearDepthStencilView`: flags and stencil, depth and rectangle count, the view, the rectangles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClearDepthStencilView<'a> {
    /// Which of depth and stencil are cleared.
    pub flags: u32,
    /// The stencil value.
    pub stencil: u32,
    /// The depth value.
    pub depth: f32,
    /// The view.
    pub view: RtvView,
    /// The rectangles, or none for the whole view.
    pub rects: Items<'a, Rect>,
}

impl<'a> Call<'a> for ClearDepthStencilView<'a> {
    const OPCODE: Opcode = Opcode::ClearDepthStencilView;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.flags)?;
        w.u32(self.stencil)?;
        self.depth.put(w)?;
        w.u32(self.rects.len() as u32)?;
        self.view.put(w)?;
        self.rects.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let flags = r.u32()?;
        let stencil = r.u32()?;
        let depth = f32::get(&mut r)?;
        let n = r.u32()? as usize;
        let view = RtvView::get(&mut r)?;
        let rects = Items::read(&mut r, n)?;
        r.finish()?;
        Some(ClearDepthStencilView { flags, stencil, depth, view, rects })
    }
    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        self.view.visit(f);
    }
}

/// `ClearRenderTargetView`: the color (two words), the rectangle count, the view, the rectangles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClearRenderTargetView<'a> {
    /// The clear color.
    pub color: [f32; 4],
    /// The view.
    pub view: RtvView,
    /// The rectangles, or none for the whole view.
    pub rects: Items<'a, Rect>,
}

impl<'a> Call<'a> for ClearRenderTargetView<'a> {
    const OPCODE: Opcode = Opcode::ClearRenderTargetView;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        self.color.put(w)?;
        w.u32(self.rects.len() as u32)?;
        self.view.put(w)?;
        self.rects.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let color = <[f32; 4]>::get(&mut r)?;
        let n = r.u32()? as usize;
        let view = RtvView::get(&mut r)?;
        let rects = Items::read(&mut r, n)?;
        r.finish()?;
        Some(ClearRenderTargetView { color, view, rects })
    }
    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        self.view.visit(f);
    }
}

macro_rules! copy_texture {
    ($($name:ident = $op:ident, $has_flags:literal, $doc:literal;)*) => {$(
        #[doc = $doc]
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct $name {
            /// The destination.
            pub dst: CopyLocation,
            /// The source.
            pub src: CopyLocation,
            /// Destination x.
            pub x: u32,
            /// Destination y.
            pub y: u32,
            /// Destination z.
            pub z: u32,
            /// The source box, if the title passed one.
            pub source_box: Option<CopyBox>,
            /// The console's flags (0 for the plain call).
            pub flags: u32,
        }

        impl<'a> Call<'a> for $name {
            const OPCODE: Opcode = Opcode::$op;
            fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
                w.u32(self.x)?;
                w.u32(self.y)?;
                w.u32(self.z)?;
                w.u32(self.source_box.is_some() as u32)?;
                self.dst.put(w)?;
                self.src.put(w)?;
                self.source_box.unwrap_or(CopyBox { left: 0, top: 0, front: 0, right: 0, bottom: 0, back: 0 }).put(w)?;
                if $has_flags {
                    w.u32(self.flags)?;
                }
                Ok(())
            }
            fn decode(args: &'a [u64]) -> Option<Self> {
                let mut r = Unpacker::new(args);
                let (x, y, z) = (r.u32()?, r.u32()?, r.u32()?);
                let boxed = r.u32()?;
                if boxed > 1 {
                    return None;
                }
                let dst = CopyLocation::get(&mut r)?;
                let src = CopyLocation::get(&mut r)?;
                let b = CopyBox::get(&mut r)?;
                let flags = if $has_flags { r.u32()? } else { 0 };
                r.finish()?;
                Some($name { dst, src, x, y, z, source_box: (boxed == 1).then_some(b), flags })
            }
            fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
                self.dst.visit(f);
                self.src.visit(f);
            }
        }
    )*};
}

copy_texture! {
    CopyTextureRegion = CopyTextureRegion, false, "`CopyTextureRegion`: x, y, z and the box flag, the two locations, the box (zeros when absent).";
    CopyTextureRegionX = CopyTextureRegionX, true, "`CopyTextureRegionX`: as `CopyTextureRegion`, then the console's flags.";
}

/// One group of an enhanced barrier call, as read from the wire.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarrierGroupRef<'a> {
    /// 0 global, 1 texture, 2 buffer (the interface's group types).
    pub kind: u32,
    /// How many barriers.
    pub count: u32,
    /// Bytes of one barrier as the title built it.
    pub element_bytes: u32,
    /// The barriers' bytes, padded to whole words.
    pub data: &'a [u64],
}

/// `Barrier`: the enhanced barrier call. A group count, then per group `(kind, count)`, the bytes of
/// one barrier, and the barriers' bytes padded to words. VIctory reads only the count of groups
/// (`list.rs` `barrier_groups`), so a recorder has to read the groups itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Barrier<'a> {
    /// How many groups.
    pub groups: u32,
    /// The groups as encoded.
    pub words: &'a [u64],
}

impl<'a> Barrier<'a> {
    /// The groups in order; `None` where the encoding is damaged.
    pub fn iter(&self) -> impl Iterator<Item = Option<BarrierGroupRef<'a>>> + 'a {
        let mut rest = self.words;
        (0..self.groups).map(move |_| {
            let (&head, tail) = rest.split_first()?;
            let (&elem, tail) = tail.split_first()?;
            let (kind, count) = (head as u32, (head >> 32) as u32);
            let n = (count as usize).checked_mul(elem as usize)?.div_ceil(8);
            let data = tail.get(..n)?;
            rest = &tail[n..];
            Some(BarrierGroupRef { kind, count, element_bytes: elem as u32, data })
        })
    }

    /// Appends one group to `w` (after the group count was written with [`Barrier::begin`]).
    pub fn put_group(w: &mut ArgWriter<'_>, kind: u32, count: u32, element_bytes: u32, bytes: &[u8]) -> Result<(), WriteError> {
        w.u32(kind)?;
        w.u32(count)?;
        w.u64(u64::from(element_bytes))?;
        Blob::Typed(bytes).put_all(w)
    }

    /// Starts the arguments with the group count.
    pub fn begin(w: &mut ArgWriter<'_>, groups: u32) -> Result<(), WriteError> {
        w.u64(u64::from(groups))
    }
}

impl<'a> Call<'a> for Barrier<'a> {
    const OPCODE: Opcode = Opcode::Barrier;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        Barrier::begin(w, self.groups)?;
        w.words(self.words)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let (&n, words) = args.split_first()?;
        let groups = u32::try_from(n).ok()?;
        let b = Barrier { groups, words };
        let mut used = 0usize;
        for g in b.iter() {
            used += 2 + g?.data.len();
        }
        (used == words.len()).then_some(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::ObjectKind;

    fn round<'a, C: Call<'a> + PartialEq + core::fmt::Debug>(c: C, buf: &'a mut [u64; 256]) {
        let mut w = ArgWriter::new(buf);
        c.encode(&mut w).unwrap();
        let n = w.finish();
        let got = C::decode(&buf[..n]);
        assert_eq!(got.as_ref(), Some(&c));
    }

    #[test]
    fn layouts_of_the_first_calls_do_not_change() {
        let mut buf = [0u64; 8];
        let mut w = ArgWriter::new(&mut buf);
        DrawIndexedInstanced { index_count_per_instance: 600, instance_count: 1, start_index: 12, base_vertex: -4, start_instance: 3 }
            .encode(&mut w)
            .unwrap();
        assert_eq!(w.finish(), 3);
        assert_eq!(buf[0], 600 | 1 << 32);
        assert_eq!(buf[1], 12 | u64::from(-4i32 as u32) << 32);
        assert_eq!(buf[2], 3);
    }

    #[test]
    fn blend_factor_wire_distinguishes_null_and_explicit_values() {
        // Both producers record a pointer-presence word followed by four floats.
        // recorder/victory-recorder.patch:456 and tessera-shim/src/list.rs:372.
        let null = OMSetBlendFactor { present: 0, factor: [0.0; 4] };
        let explicit = OMSetBlendFactor { present: 1, factor: [0.25, 0.5, 0.75, 1.0] };
        let explicit_words = [0x3e80_0000_0000_0001, 0x3f40_0000_3f00_0000, 0x3f80_0000];
        assert_eq!(OMSetBlendFactor::decode(&[0; 3]), Some(null));
        assert_eq!(OMSetBlendFactor::decode(&explicit_words), Some(explicit));
        assert_eq!(OMSetBlendFactor::decode(&explicit_words[..2]), None);
        let mut buf = [0u64; 256];
        round(null, &mut buf);
        round(explicit, &mut buf);
    }

    #[test]
    fn viewports_and_rects() {
        let vp = [Viewport { x: 0.0, y: 0.0, width: 1280.0, height: 720.0, min_depth: 0.0, max_depth: 1.0 }; 2];
        let mut buf = [0u64; 256];
        round(RSSetViewports { viewports: Items::Typed(&vp) }, &mut buf);
        let rects = [Rect { left: 0, top: 0, right: 640, bottom: 360 }];
        let mut buf = [0u64; 256];
        round(RSSetScissorRects { rects: Items::Typed(&rects) }, &mut buf);
        // A count that does not match the words is damage.
        assert!(RSSetViewports::decode(&[5]).is_none());
    }

    #[test]
    fn barriers_and_state() {
        let b = [
            ResourceBarrierDesc { kind: 0, flags: 0, a: ObjectId::new(ObjectKind::Resource, 3).unwrap(), b: 0xffff_ffff, before: 1, after: 2 },
            ResourceBarrierDesc { kind: 2, flags: 0, a: ObjectId::NULL, b: 0, before: 0, after: 0 },
        ];
        let mut buf = [0u64; 256];
        round(ResourceBarrier { barriers: Items::Typed(&b) }, &mut buf);
        let a = ObjectId::new(ObjectKind::DescriptorHeap, 1).unwrap();
        let c = ObjectId::new(ObjectKind::DescriptorHeap, 2).unwrap();
        let mut buf = [0u64; 256];
        round(SetDescriptorHeaps { count: 2, heaps: [a, c] }, &mut buf);
        let mut buf = [0u64; 256];
        round(SetDescriptorHeaps { count: 1, heaps: [a, ObjectId::NULL] }, &mut buf);
        assert_eq!(SetDescriptorHeaps::decode(&[3, 1, 2, 3]), None);
    }

    #[test]
    fn vertex_buffers() {
        let mut views = [VertexBufferView::default(); MAX_VERTEX_BUFFERS];
        views[0] = VertexBufferView { address: 0x7000_0000_0000, size: 4096, stride: 32 };
        views[1] = VertexBufferView { address: 0x7000_0001_0000, size: 8192, stride: 16 };
        let mut buf = [0u64; 256];
        round(IASetVertexBuffers { start_slot: 1, count: 2, views }, &mut buf);
        assert_eq!(IASetVertexBuffers::decode(&[40 << 32]), None);
    }

    #[test]
    fn constants_targets_clears_copies() {
        let vals = [1u32, 2, 3];
        let mut buf = [0u64; 256];
        round(SetGraphicsRoot32BitConstants { slot: 4, offset: 2, values: Words32::Typed(&vals) }, &mut buf);
        let mut buf = [0u64; 256];
        round(SetComputeRoot32BitConstants { slot: 1, offset: 0, values: Words32::Typed(&[]) }, &mut buf);
        let view = RtvView { resource: ObjectId::new(ObjectKind::Resource, 9).unwrap(), described: 1, desc: [1, 2, 3, 4, 5, 6] };
        let views = [view, view, view];
        let mut buf = [0u64; 256];
        round(OMSetRenderTargets { count: 3, depth_present: 1, present_mask: 0b101, views: Items::Typed(&views) }, &mut buf);
        // The mask must agree with the number of views.
        let mut w_buf = [0u64; 256];
        let mut w = ArgWriter::new(&mut w_buf);
        OMSetRenderTargets { count: 3, depth_present: 0, present_mask: 0b111, views: Items::Typed(&views[..1]) }.encode(&mut w).unwrap();
        let n = w.finish();
        assert!(OMSetRenderTargets::decode(&w_buf[..n]).is_none());
        let rects = [Rect { left: 1, top: 2, right: 3, bottom: 4 }];
        let mut buf = [0u64; 256];
        round(ClearRenderTargetView { color: [0.0, 0.5, 1.0, 1.0], view, rects: Items::Typed(&rects) }, &mut buf);
        let mut buf = [0u64; 256];
        round(ClearDepthStencilView { flags: 3, stencil: 7, depth: 0.0, view, rects: Items::Typed(&[]) }, &mut buf);
        let loc = CopyLocation { resource: view.resource, kind: 1, offset_or_subresource: 256, format: 28, width: 4, height: 4, depth: 1, row_pitch: 256 };
        let boxed = CopyBox { left: 0, top: 0, front: 0, right: 4, bottom: 4, back: 1 };
        let mut buf = [0u64; 256];
        round(CopyTextureRegion { dst: loc, src: loc, x: 1, y: 2, z: 3, source_box: Some(boxed), flags: 0 }, &mut buf);
        let mut buf = [0u64; 256];
        round(CopyTextureRegionX { dst: loc, src: loc, x: 1, y: 2, z: 3, source_box: None, flags: 9 }, &mut buf);
    }

    #[test]
    fn enhanced_barrier_groups() {
        let mut buf = [0u64; 64];
        let mut w = ArgWriter::new(&mut buf);
        Barrier::begin(&mut w, 2).unwrap();
        Barrier::put_group(&mut w, 2, 1, 40, &[7u8; 40]).unwrap();
        Barrier::put_group(&mut w, 0, 2, 24, &[1u8; 48]).unwrap();
        let n = w.finish();
        let got = Barrier::decode(&buf[..n]).unwrap();
        let groups: std::vec::Vec<_> = got.iter().map(|g| g.unwrap()).collect();
        assert_eq!((groups[0].kind, groups[0].count, groups[0].element_bytes), (2, 1, 40));
        assert_eq!(groups[1].data.len(), 6);
        // Group data that runs past the record is damage.
        assert!(Barrier::decode(&buf[..n - 1]).is_none());
    }
}
