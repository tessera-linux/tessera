//! Every record layout in one enum, for tools that read records without knowing their opcode.

use crate::calls::Call;
use crate::object::ObjectId;
use crate::record::Opcode;

/// A decoded record of any opcode. It is a transient value, so the size of the largest variant is
/// not a cost worth boxing for.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnyCall<'a> {
    /// See [`crate::calls::Close`].
    Close(crate::calls::Close),
    /// See [`crate::calls::Reset`].
    Reset(crate::calls::Reset),
    /// See [`crate::calls::ResetX`].
    ResetX(crate::calls::ResetX),
    /// See [`crate::calls::DrawInstanced`].
    DrawInstanced(crate::calls::DrawInstanced),
    /// See [`crate::calls::DrawIndexedInstanced`].
    DrawIndexedInstanced(crate::calls::DrawIndexedInstanced),
    /// See [`crate::calls::Dispatch`].
    Dispatch(crate::calls::Dispatch),
    /// See [`crate::calls::DispatchX`].
    DispatchX(crate::calls::DispatchX),
    /// See [`crate::calls::DispatchMesh`].
    DispatchMesh(crate::calls::DispatchMesh),
    /// See [`crate::calls::DispatchMeshX`].
    DispatchMeshX(crate::calls::DispatchMeshX),
    /// See [`crate::calls::CopyBufferRegion`].
    CopyBufferRegion(crate::calls::CopyBufferRegion),
    /// See [`crate::calls::CopyResource`].
    CopyResource(crate::calls::CopyResource),
    /// See [`crate::calls::CopyResourceX`].
    CopyResourceX(crate::calls::CopyResourceX),
    /// See [`crate::calls::ResolveSubresource`].
    ResolveSubresource(crate::calls::ResolveSubresource),
    /// See [`crate::calls::IASetPrimitiveTopology`].
    IASetPrimitiveTopology(crate::calls::IASetPrimitiveTopology),
    /// See [`crate::calls::OMSetBlendFactor`].
    OMSetBlendFactor(crate::calls::OMSetBlendFactor),
    /// See [`crate::calls::OMSetStencilRef`].
    OMSetStencilRef(crate::calls::OMSetStencilRef),
    /// See [`crate::calls::SetPipelineState`].
    SetPipelineState(crate::calls::SetPipelineState),
    /// See [`crate::calls::BeginQuery`].
    BeginQuery(crate::calls::BeginQuery),
    /// See [`crate::calls::EndQuery`].
    EndQuery(crate::calls::EndQuery),
    /// See [`crate::calls::ResolveQueryData`].
    ResolveQueryData(crate::calls::ResolveQueryData),
    /// See [`crate::calls::SetComputeRootSignature`].
    SetComputeRootSignature(crate::calls::SetComputeRootSignature),
    /// See [`crate::calls::SetGraphicsRootSignature`].
    SetGraphicsRootSignature(crate::calls::SetGraphicsRootSignature),
    /// See [`crate::calls::SetComputeRootDescriptorTable`].
    SetComputeRootDescriptorTable(crate::calls::SetComputeRootDescriptorTable),
    /// See [`crate::calls::SetGraphicsRootDescriptorTable`].
    SetGraphicsRootDescriptorTable(crate::calls::SetGraphicsRootDescriptorTable),
    /// See [`crate::calls::SetComputeRoot32BitConstant`].
    SetComputeRoot32BitConstant(crate::calls::SetComputeRoot32BitConstant),
    /// See [`crate::calls::SetGraphicsRoot32BitConstant`].
    SetGraphicsRoot32BitConstant(crate::calls::SetGraphicsRoot32BitConstant),
    /// See [`crate::calls::SetComputeRootConstantBufferView`].
    SetComputeRootConstantBufferView(crate::calls::SetComputeRootConstantBufferView),
    /// See [`crate::calls::SetGraphicsRootConstantBufferView`].
    SetGraphicsRootConstantBufferView(crate::calls::SetGraphicsRootConstantBufferView),
    /// See [`crate::calls::SetComputeRootShaderResourceView`].
    SetComputeRootShaderResourceView(crate::calls::SetComputeRootShaderResourceView),
    /// See [`crate::calls::SetGraphicsRootShaderResourceView`].
    SetGraphicsRootShaderResourceView(crate::calls::SetGraphicsRootShaderResourceView),
    /// See [`crate::calls::SetComputeRootUnorderedAccessView`].
    SetComputeRootUnorderedAccessView(crate::calls::SetComputeRootUnorderedAccessView),
    /// See [`crate::calls::SetGraphicsRootUnorderedAccessView`].
    SetGraphicsRootUnorderedAccessView(crate::calls::SetGraphicsRootUnorderedAccessView),
    /// See [`crate::calls::IASetIndexBuffer`].
    IASetIndexBuffer(crate::calls::IASetIndexBuffer),
    /// See [`crate::calls::ExecuteIndirect`].
    ExecuteIndirect(crate::calls::ExecuteIndirect),
    /// See [`crate::calls::CopyMemoryToMemoryX`].
    CopyMemoryToMemoryX(crate::calls::CopyMemoryToMemoryX),
    /// See [`crate::calls::OMSetDepthBoundsX`].
    OMSetDepthBoundsX(crate::calls::OMSetDepthBoundsX),
    /// See [`crate::calls::Write32BitValueBottomOfPipeX`].
    Write32BitValueBottomOfPipeX(crate::calls::Write32BitValueBottomOfPipeX),
    /// See [`crate::calls::Write64BitValueBottomOfPipeX`].
    Write64BitValueBottomOfPipeX(crate::calls::Write64BitValueBottomOfPipeX),
    /// See [`crate::calls::Wait32BitValueX`].
    Wait32BitValueX(crate::calls::Wait32BitValueX),
    /// See [`crate::calls::Wait64BitValueX`].
    Wait64BitValueX(crate::calls::Wait64BitValueX),
    /// See [`crate::calls::SetPixelShaderDepthForceZOrderX`].
    SetPixelShaderDepthForceZOrderX(crate::calls::SetPixelShaderDepthForceZOrderX),
    /// See [`crate::calls::DriverHintX`].
    DriverHintX(crate::calls::DriverHintX),
    /// See [`crate::calls::RSSetShadingRate`].
    RSSetShadingRate(crate::calls::RSSetShadingRate),
    /// See [`crate::calls::SyncTopOfPipeX`].
    SyncTopOfPipeX(crate::calls::SyncTopOfPipeX),
    /// See [`crate::calls::SyncBottomOfPipeX`].
    SyncBottomOfPipeX(crate::calls::SyncBottomOfPipeX),
    /// See [`crate::calls::OMSetSampleMaskX`].
    OMSetSampleMaskX(crate::calls::OMSetSampleMaskX),
    /// See [`crate::calls::AllocateFromCommandAllocatorX`].
    AllocateFromCommandAllocatorX(crate::calls::AllocateFromCommandAllocatorX),
    /// See [`crate::calls::Unimplemented`].
    Unimplemented(crate::calls::Unimplemented),
    /// See [`crate::calls::SetDescriptorHeaps`].
    SetDescriptorHeaps(crate::calls::SetDescriptorHeaps),
    /// See [`crate::calls::IASetVertexBuffers`].
    IASetVertexBuffers(crate::calls::IASetVertexBuffers),
    /// See [`crate::calls::CopyTextureRegion`].
    CopyTextureRegion(crate::calls::CopyTextureRegion),
    /// See [`crate::calls::CopyTextureRegionX`].
    CopyTextureRegionX(crate::calls::CopyTextureRegionX),
    /// See [`crate::queue::Signal`].
    Signal(crate::queue::Signal),
    /// See [`crate::queue::Wait`].
    Wait(crate::queue::Wait),
    /// See [`crate::memory::Reserve`].
    Reserve(crate::memory::Reserve),
    /// See [`crate::memory::Release`].
    Release(crate::memory::Release),
    /// See [`crate::memory::AllocPages`].
    AllocPages(crate::memory::AllocPages),
    /// See [`crate::memory::FreePages`].
    FreePages(crate::memory::FreePages),
    /// See [`crate::memory::UnmapPages`].
    UnmapPages(crate::memory::UnmapPages),
    /// See [`crate::memory::MapAlias`].
    MapAlias(crate::memory::MapAlias),
    /// See [`crate::memory::MemSync`].
    MemSync(crate::memory::MemSync),
    /// See [`crate::create::CreateQueue`].
    CreateQueue(crate::create::CreateQueue),
    /// See [`crate::create::CreateAllocator`].
    CreateAllocator(crate::create::CreateAllocator),
    /// See [`crate::create::CreateList`].
    CreateList(crate::create::CreateList),
    /// See [`crate::create::CreateHeap`].
    CreateHeap(crate::create::CreateHeap),
    /// See [`crate::create::CreateResource`].
    CreateResource(crate::create::CreateResource),
    /// See [`crate::create::CreateDescriptorHeap`].
    CreateDescriptorHeap(crate::create::CreateDescriptorHeap),
    /// See [`crate::create::CreateQueryHeap`].
    CreateQueryHeap(crate::create::CreateQueryHeap),
    /// See [`crate::create::CreateFence`].
    CreateFence(crate::create::CreateFence),
    /// See [`crate::create::RegisterPagePool`].
    RegisterPagePool(crate::create::RegisterPagePool),
    /// See [`crate::create::UnregisterPagePool`].
    UnregisterPagePool(crate::create::UnregisterPagePool),
    /// See [`crate::create::ReleaseObject`].
    ReleaseObject(crate::create::ReleaseObject),
    /// See [`crate::views::DefineShape`].
    DefineShape(crate::views::DefineShape),
    /// See [`crate::views::CaptureStart`].
    CaptureStart(crate::views::CaptureStart),
    /// See [`crate::views::CaptureEnd`].
    CaptureEnd(crate::views::CaptureEnd),
    /// See [`crate::calls::RSSetViewports`].
    RSSetViewports(crate::calls::RSSetViewports<'a>),
    /// See [`crate::calls::RSSetScissorRects`].
    RSSetScissorRects(crate::calls::RSSetScissorRects<'a>),
    /// See [`crate::calls::ResourceBarrier`].
    ResourceBarrier(crate::calls::ResourceBarrier<'a>),
    /// See [`crate::calls::SetComputeRoot32BitConstants`].
    SetComputeRoot32BitConstants(crate::calls::SetComputeRoot32BitConstants<'a>),
    /// See [`crate::calls::SetGraphicsRoot32BitConstants`].
    SetGraphicsRoot32BitConstants(crate::calls::SetGraphicsRoot32BitConstants<'a>),
    /// See [`crate::calls::OMSetRenderTargets`].
    OMSetRenderTargets(crate::calls::OMSetRenderTargets<'a>),
    /// See [`crate::calls::ClearDepthStencilView`].
    ClearDepthStencilView(crate::calls::ClearDepthStencilView<'a>),
    /// See [`crate::calls::ClearRenderTargetView`].
    ClearRenderTargetView(crate::calls::ClearRenderTargetView<'a>),
    /// See [`crate::calls::Barrier`].
    Barrier(crate::calls::Barrier<'a>),
    /// See [`crate::queue::Execute`].
    Execute(crate::queue::Execute<'a>),
    /// See [`crate::queue::Present`].
    Present(crate::queue::Present<'a>),
    /// See [`crate::queue::PresentPlanes`].
    PresentPlanes(crate::queue::PresentPlanes<'a>),
    /// See [`crate::queue::CopyPageMappings`].
    CopyPageMappings(crate::queue::CopyPageMappings<'a>),
    /// See [`crate::memory::MapPages`].
    MapPages(crate::memory::MapPages<'a>),
    /// See [`crate::memory::MapScatter`].
    MapScatter(crate::memory::MapScatter<'a>),
    /// See [`crate::create::CreateRootSignature`].
    CreateRootSignature(crate::create::CreateRootSignature<'a>),
    /// See [`crate::create::CreateCommandSignature`].
    CreateCommandSignature(crate::create::CreateCommandSignature<'a>),
    /// See [`crate::create::CreatePipeline`].
    CreatePipeline(crate::create::CreatePipeline<'a>),
    /// See [`crate::views::DefineView`].
    DefineView(crate::views::DefineView<'a>),
}

impl<'a> AnyCall<'a> {
    /// Every opcode that has a layout, in the order of the enum. Equal to `Opcode::ALL` as a set.
    pub const COVERED: &'static [Opcode] = &[
        Opcode::Close,
        Opcode::Reset,
        Opcode::ResetX,
        Opcode::DrawInstanced,
        Opcode::DrawIndexedInstanced,
        Opcode::Dispatch,
        Opcode::DispatchX,
        Opcode::DispatchMesh,
        Opcode::DispatchMeshX,
        Opcode::CopyBufferRegion,
        Opcode::CopyResource,
        Opcode::CopyResourceX,
        Opcode::ResolveSubresource,
        Opcode::IASetPrimitiveTopology,
        Opcode::OMSetBlendFactor,
        Opcode::OMSetStencilRef,
        Opcode::SetPipelineState,
        Opcode::BeginQuery,
        Opcode::EndQuery,
        Opcode::ResolveQueryData,
        Opcode::SetComputeRootSignature,
        Opcode::SetGraphicsRootSignature,
        Opcode::SetComputeRootDescriptorTable,
        Opcode::SetGraphicsRootDescriptorTable,
        Opcode::SetComputeRoot32BitConstant,
        Opcode::SetGraphicsRoot32BitConstant,
        Opcode::SetComputeRootConstantBufferView,
        Opcode::SetGraphicsRootConstantBufferView,
        Opcode::SetComputeRootShaderResourceView,
        Opcode::SetGraphicsRootShaderResourceView,
        Opcode::SetComputeRootUnorderedAccessView,
        Opcode::SetGraphicsRootUnorderedAccessView,
        Opcode::IASetIndexBuffer,
        Opcode::ExecuteIndirect,
        Opcode::CopyMemoryToMemoryX,
        Opcode::OMSetDepthBoundsX,
        Opcode::Write32BitValueBottomOfPipeX,
        Opcode::Write64BitValueBottomOfPipeX,
        Opcode::Wait32BitValueX,
        Opcode::Wait64BitValueX,
        Opcode::SetPixelShaderDepthForceZOrderX,
        Opcode::DriverHintX,
        Opcode::RSSetShadingRate,
        Opcode::SyncTopOfPipeX,
        Opcode::SyncBottomOfPipeX,
        Opcode::OMSetSampleMaskX,
        Opcode::AllocateFromCommandAllocatorX,
        Opcode::Unimplemented,
        Opcode::SetDescriptorHeaps,
        Opcode::IASetVertexBuffers,
        Opcode::CopyTextureRegion,
        Opcode::CopyTextureRegionX,
        Opcode::Signal,
        Opcode::Wait,
        Opcode::Reserve,
        Opcode::Release,
        Opcode::AllocPages,
        Opcode::FreePages,
        Opcode::UnmapPages,
        Opcode::MapAlias,
        Opcode::MemSync,
        Opcode::CreateQueue,
        Opcode::CreateAllocator,
        Opcode::CreateList,
        Opcode::CreateHeap,
        Opcode::CreateResource,
        Opcode::CreateDescriptorHeap,
        Opcode::CreateQueryHeap,
        Opcode::CreateFence,
        Opcode::RegisterPagePool,
        Opcode::UnregisterPagePool,
        Opcode::ReleaseObject,
        Opcode::DefineShape,
        Opcode::CaptureStart,
        Opcode::CaptureEnd,
        Opcode::RSSetViewports,
        Opcode::RSSetScissorRects,
        Opcode::ResourceBarrier,
        Opcode::SetComputeRoot32BitConstants,
        Opcode::SetGraphicsRoot32BitConstants,
        Opcode::OMSetRenderTargets,
        Opcode::ClearDepthStencilView,
        Opcode::ClearRenderTargetView,
        Opcode::Barrier,
        Opcode::Execute,
        Opcode::Present,
        Opcode::PresentPlanes,
        Opcode::CopyPageMappings,
        Opcode::MapPages,
        Opcode::MapScatter,
        Opcode::CreateRootSignature,
        Opcode::CreateCommandSignature,
        Opcode::CreatePipeline,
        Opcode::DefineView,
    ];

    /// Decodes the arguments of a record of opcode `op`. `None` when they do not fit the layout.
    pub fn decode(op: Opcode, args: &'a [u64]) -> Option<Self> {
        Some(match op {
            Opcode::Close => AnyCall::Close(<crate::calls::Close as Call<'a>>::decode(args)?),
            Opcode::Reset => AnyCall::Reset(<crate::calls::Reset as Call<'a>>::decode(args)?),
            Opcode::ResetX => AnyCall::ResetX(<crate::calls::ResetX as Call<'a>>::decode(args)?),
            Opcode::DrawInstanced => AnyCall::DrawInstanced(<crate::calls::DrawInstanced as Call<'a>>::decode(args)?),
            Opcode::DrawIndexedInstanced => AnyCall::DrawIndexedInstanced(<crate::calls::DrawIndexedInstanced as Call<'a>>::decode(args)?),
            Opcode::Dispatch => AnyCall::Dispatch(<crate::calls::Dispatch as Call<'a>>::decode(args)?),
            Opcode::DispatchX => AnyCall::DispatchX(<crate::calls::DispatchX as Call<'a>>::decode(args)?),
            Opcode::DispatchMesh => AnyCall::DispatchMesh(<crate::calls::DispatchMesh as Call<'a>>::decode(args)?),
            Opcode::DispatchMeshX => AnyCall::DispatchMeshX(<crate::calls::DispatchMeshX as Call<'a>>::decode(args)?),
            Opcode::CopyBufferRegion => AnyCall::CopyBufferRegion(<crate::calls::CopyBufferRegion as Call<'a>>::decode(args)?),
            Opcode::CopyResource => AnyCall::CopyResource(<crate::calls::CopyResource as Call<'a>>::decode(args)?),
            Opcode::CopyResourceX => AnyCall::CopyResourceX(<crate::calls::CopyResourceX as Call<'a>>::decode(args)?),
            Opcode::ResolveSubresource => AnyCall::ResolveSubresource(<crate::calls::ResolveSubresource as Call<'a>>::decode(args)?),
            Opcode::IASetPrimitiveTopology => AnyCall::IASetPrimitiveTopology(<crate::calls::IASetPrimitiveTopology as Call<'a>>::decode(args)?),
            Opcode::OMSetBlendFactor => AnyCall::OMSetBlendFactor(<crate::calls::OMSetBlendFactor as Call<'a>>::decode(args)?),
            Opcode::OMSetStencilRef => AnyCall::OMSetStencilRef(<crate::calls::OMSetStencilRef as Call<'a>>::decode(args)?),
            Opcode::SetPipelineState => AnyCall::SetPipelineState(<crate::calls::SetPipelineState as Call<'a>>::decode(args)?),
            Opcode::BeginQuery => AnyCall::BeginQuery(<crate::calls::BeginQuery as Call<'a>>::decode(args)?),
            Opcode::EndQuery => AnyCall::EndQuery(<crate::calls::EndQuery as Call<'a>>::decode(args)?),
            Opcode::ResolveQueryData => AnyCall::ResolveQueryData(<crate::calls::ResolveQueryData as Call<'a>>::decode(args)?),
            Opcode::SetComputeRootSignature => AnyCall::SetComputeRootSignature(<crate::calls::SetComputeRootSignature as Call<'a>>::decode(args)?),
            Opcode::SetGraphicsRootSignature => AnyCall::SetGraphicsRootSignature(<crate::calls::SetGraphicsRootSignature as Call<'a>>::decode(args)?),
            Opcode::SetComputeRootDescriptorTable => AnyCall::SetComputeRootDescriptorTable(<crate::calls::SetComputeRootDescriptorTable as Call<'a>>::decode(args)?),
            Opcode::SetGraphicsRootDescriptorTable => AnyCall::SetGraphicsRootDescriptorTable(<crate::calls::SetGraphicsRootDescriptorTable as Call<'a>>::decode(args)?),
            Opcode::SetComputeRoot32BitConstant => AnyCall::SetComputeRoot32BitConstant(<crate::calls::SetComputeRoot32BitConstant as Call<'a>>::decode(args)?),
            Opcode::SetGraphicsRoot32BitConstant => AnyCall::SetGraphicsRoot32BitConstant(<crate::calls::SetGraphicsRoot32BitConstant as Call<'a>>::decode(args)?),
            Opcode::SetComputeRootConstantBufferView => AnyCall::SetComputeRootConstantBufferView(<crate::calls::SetComputeRootConstantBufferView as Call<'a>>::decode(args)?),
            Opcode::SetGraphicsRootConstantBufferView => AnyCall::SetGraphicsRootConstantBufferView(<crate::calls::SetGraphicsRootConstantBufferView as Call<'a>>::decode(args)?),
            Opcode::SetComputeRootShaderResourceView => AnyCall::SetComputeRootShaderResourceView(<crate::calls::SetComputeRootShaderResourceView as Call<'a>>::decode(args)?),
            Opcode::SetGraphicsRootShaderResourceView => AnyCall::SetGraphicsRootShaderResourceView(<crate::calls::SetGraphicsRootShaderResourceView as Call<'a>>::decode(args)?),
            Opcode::SetComputeRootUnorderedAccessView => AnyCall::SetComputeRootUnorderedAccessView(<crate::calls::SetComputeRootUnorderedAccessView as Call<'a>>::decode(args)?),
            Opcode::SetGraphicsRootUnorderedAccessView => AnyCall::SetGraphicsRootUnorderedAccessView(<crate::calls::SetGraphicsRootUnorderedAccessView as Call<'a>>::decode(args)?),
            Opcode::IASetIndexBuffer => AnyCall::IASetIndexBuffer(<crate::calls::IASetIndexBuffer as Call<'a>>::decode(args)?),
            Opcode::ExecuteIndirect => AnyCall::ExecuteIndirect(<crate::calls::ExecuteIndirect as Call<'a>>::decode(args)?),
            Opcode::CopyMemoryToMemoryX => AnyCall::CopyMemoryToMemoryX(<crate::calls::CopyMemoryToMemoryX as Call<'a>>::decode(args)?),
            Opcode::OMSetDepthBoundsX => AnyCall::OMSetDepthBoundsX(<crate::calls::OMSetDepthBoundsX as Call<'a>>::decode(args)?),
            Opcode::Write32BitValueBottomOfPipeX => AnyCall::Write32BitValueBottomOfPipeX(<crate::calls::Write32BitValueBottomOfPipeX as Call<'a>>::decode(args)?),
            Opcode::Write64BitValueBottomOfPipeX => AnyCall::Write64BitValueBottomOfPipeX(<crate::calls::Write64BitValueBottomOfPipeX as Call<'a>>::decode(args)?),
            Opcode::Wait32BitValueX => AnyCall::Wait32BitValueX(<crate::calls::Wait32BitValueX as Call<'a>>::decode(args)?),
            Opcode::Wait64BitValueX => AnyCall::Wait64BitValueX(<crate::calls::Wait64BitValueX as Call<'a>>::decode(args)?),
            Opcode::SetPixelShaderDepthForceZOrderX => AnyCall::SetPixelShaderDepthForceZOrderX(<crate::calls::SetPixelShaderDepthForceZOrderX as Call<'a>>::decode(args)?),
            Opcode::DriverHintX => AnyCall::DriverHintX(<crate::calls::DriverHintX as Call<'a>>::decode(args)?),
            Opcode::RSSetShadingRate => AnyCall::RSSetShadingRate(<crate::calls::RSSetShadingRate as Call<'a>>::decode(args)?),
            Opcode::SyncTopOfPipeX => AnyCall::SyncTopOfPipeX(<crate::calls::SyncTopOfPipeX as Call<'a>>::decode(args)?),
            Opcode::SyncBottomOfPipeX => AnyCall::SyncBottomOfPipeX(<crate::calls::SyncBottomOfPipeX as Call<'a>>::decode(args)?),
            Opcode::OMSetSampleMaskX => AnyCall::OMSetSampleMaskX(<crate::calls::OMSetSampleMaskX as Call<'a>>::decode(args)?),
            Opcode::AllocateFromCommandAllocatorX => AnyCall::AllocateFromCommandAllocatorX(<crate::calls::AllocateFromCommandAllocatorX as Call<'a>>::decode(args)?),
            Opcode::Unimplemented => AnyCall::Unimplemented(<crate::calls::Unimplemented as Call<'a>>::decode(args)?),
            Opcode::SetDescriptorHeaps => AnyCall::SetDescriptorHeaps(<crate::calls::SetDescriptorHeaps as Call<'a>>::decode(args)?),
            Opcode::IASetVertexBuffers => AnyCall::IASetVertexBuffers(<crate::calls::IASetVertexBuffers as Call<'a>>::decode(args)?),
            Opcode::CopyTextureRegion => AnyCall::CopyTextureRegion(<crate::calls::CopyTextureRegion as Call<'a>>::decode(args)?),
            Opcode::CopyTextureRegionX => AnyCall::CopyTextureRegionX(<crate::calls::CopyTextureRegionX as Call<'a>>::decode(args)?),
            Opcode::Signal => AnyCall::Signal(<crate::queue::Signal as Call<'a>>::decode(args)?),
            Opcode::Wait => AnyCall::Wait(<crate::queue::Wait as Call<'a>>::decode(args)?),
            Opcode::Reserve => AnyCall::Reserve(<crate::memory::Reserve as Call<'a>>::decode(args)?),
            Opcode::Release => AnyCall::Release(<crate::memory::Release as Call<'a>>::decode(args)?),
            Opcode::AllocPages => AnyCall::AllocPages(<crate::memory::AllocPages as Call<'a>>::decode(args)?),
            Opcode::FreePages => AnyCall::FreePages(<crate::memory::FreePages as Call<'a>>::decode(args)?),
            Opcode::UnmapPages => AnyCall::UnmapPages(<crate::memory::UnmapPages as Call<'a>>::decode(args)?),
            Opcode::MapAlias => AnyCall::MapAlias(<crate::memory::MapAlias as Call<'a>>::decode(args)?),
            Opcode::MemSync => AnyCall::MemSync(<crate::memory::MemSync as Call<'a>>::decode(args)?),
            Opcode::CreateQueue => AnyCall::CreateQueue(<crate::create::CreateQueue as Call<'a>>::decode(args)?),
            Opcode::CreateAllocator => AnyCall::CreateAllocator(<crate::create::CreateAllocator as Call<'a>>::decode(args)?),
            Opcode::CreateList => AnyCall::CreateList(<crate::create::CreateList as Call<'a>>::decode(args)?),
            Opcode::CreateHeap => AnyCall::CreateHeap(<crate::create::CreateHeap as Call<'a>>::decode(args)?),
            Opcode::CreateResource => AnyCall::CreateResource(<crate::create::CreateResource as Call<'a>>::decode(args)?),
            Opcode::CreateDescriptorHeap => AnyCall::CreateDescriptorHeap(<crate::create::CreateDescriptorHeap as Call<'a>>::decode(args)?),
            Opcode::CreateQueryHeap => AnyCall::CreateQueryHeap(<crate::create::CreateQueryHeap as Call<'a>>::decode(args)?),
            Opcode::CreateFence => AnyCall::CreateFence(<crate::create::CreateFence as Call<'a>>::decode(args)?),
            Opcode::RegisterPagePool => AnyCall::RegisterPagePool(<crate::create::RegisterPagePool as Call<'a>>::decode(args)?),
            Opcode::UnregisterPagePool => AnyCall::UnregisterPagePool(<crate::create::UnregisterPagePool as Call<'a>>::decode(args)?),
            Opcode::ReleaseObject => AnyCall::ReleaseObject(<crate::create::ReleaseObject as Call<'a>>::decode(args)?),
            Opcode::DefineShape => AnyCall::DefineShape(<crate::views::DefineShape as Call<'a>>::decode(args)?),
            Opcode::CaptureStart => AnyCall::CaptureStart(<crate::views::CaptureStart as Call<'a>>::decode(args)?),
            Opcode::CaptureEnd => AnyCall::CaptureEnd(<crate::views::CaptureEnd as Call<'a>>::decode(args)?),
            Opcode::RSSetViewports => AnyCall::RSSetViewports(<crate::calls::RSSetViewports as Call<'a>>::decode(args)?),
            Opcode::RSSetScissorRects => AnyCall::RSSetScissorRects(<crate::calls::RSSetScissorRects as Call<'a>>::decode(args)?),
            Opcode::ResourceBarrier => AnyCall::ResourceBarrier(<crate::calls::ResourceBarrier as Call<'a>>::decode(args)?),
            Opcode::SetComputeRoot32BitConstants => AnyCall::SetComputeRoot32BitConstants(<crate::calls::SetComputeRoot32BitConstants as Call<'a>>::decode(args)?),
            Opcode::SetGraphicsRoot32BitConstants => AnyCall::SetGraphicsRoot32BitConstants(<crate::calls::SetGraphicsRoot32BitConstants as Call<'a>>::decode(args)?),
            Opcode::OMSetRenderTargets => AnyCall::OMSetRenderTargets(<crate::calls::OMSetRenderTargets as Call<'a>>::decode(args)?),
            Opcode::ClearDepthStencilView => AnyCall::ClearDepthStencilView(<crate::calls::ClearDepthStencilView as Call<'a>>::decode(args)?),
            Opcode::ClearRenderTargetView => AnyCall::ClearRenderTargetView(<crate::calls::ClearRenderTargetView as Call<'a>>::decode(args)?),
            Opcode::Barrier => AnyCall::Barrier(<crate::calls::Barrier as Call<'a>>::decode(args)?),
            Opcode::Execute => AnyCall::Execute(<crate::queue::Execute as Call<'a>>::decode(args)?),
            Opcode::Present => AnyCall::Present(<crate::queue::Present as Call<'a>>::decode(args)?),
            Opcode::PresentPlanes => AnyCall::PresentPlanes(<crate::queue::PresentPlanes as Call<'a>>::decode(args)?),
            Opcode::CopyPageMappings => AnyCall::CopyPageMappings(<crate::queue::CopyPageMappings as Call<'a>>::decode(args)?),
            Opcode::MapPages => AnyCall::MapPages(<crate::memory::MapPages as Call<'a>>::decode(args)?),
            Opcode::MapScatter => AnyCall::MapScatter(<crate::memory::MapScatter as Call<'a>>::decode(args)?),
            Opcode::CreateRootSignature => AnyCall::CreateRootSignature(<crate::create::CreateRootSignature as Call<'a>>::decode(args)?),
            Opcode::CreateCommandSignature => AnyCall::CreateCommandSignature(<crate::create::CreateCommandSignature as Call<'a>>::decode(args)?),
            Opcode::CreatePipeline => AnyCall::CreatePipeline(<crate::create::CreatePipeline as Call<'a>>::decode(args)?),
            Opcode::DefineView => AnyCall::DefineView(<crate::views::DefineView as Call<'a>>::decode(args)?),
        })
    }

    /// The opcode of this record.
    pub fn opcode(&self) -> Opcode {
        match self {
            AnyCall::Close(_) => Opcode::Close,
            AnyCall::Reset(_) => Opcode::Reset,
            AnyCall::ResetX(_) => Opcode::ResetX,
            AnyCall::DrawInstanced(_) => Opcode::DrawInstanced,
            AnyCall::DrawIndexedInstanced(_) => Opcode::DrawIndexedInstanced,
            AnyCall::Dispatch(_) => Opcode::Dispatch,
            AnyCall::DispatchX(_) => Opcode::DispatchX,
            AnyCall::DispatchMesh(_) => Opcode::DispatchMesh,
            AnyCall::DispatchMeshX(_) => Opcode::DispatchMeshX,
            AnyCall::CopyBufferRegion(_) => Opcode::CopyBufferRegion,
            AnyCall::CopyResource(_) => Opcode::CopyResource,
            AnyCall::CopyResourceX(_) => Opcode::CopyResourceX,
            AnyCall::ResolveSubresource(_) => Opcode::ResolveSubresource,
            AnyCall::IASetPrimitiveTopology(_) => Opcode::IASetPrimitiveTopology,
            AnyCall::OMSetBlendFactor(_) => Opcode::OMSetBlendFactor,
            AnyCall::OMSetStencilRef(_) => Opcode::OMSetStencilRef,
            AnyCall::SetPipelineState(_) => Opcode::SetPipelineState,
            AnyCall::BeginQuery(_) => Opcode::BeginQuery,
            AnyCall::EndQuery(_) => Opcode::EndQuery,
            AnyCall::ResolveQueryData(_) => Opcode::ResolveQueryData,
            AnyCall::SetComputeRootSignature(_) => Opcode::SetComputeRootSignature,
            AnyCall::SetGraphicsRootSignature(_) => Opcode::SetGraphicsRootSignature,
            AnyCall::SetComputeRootDescriptorTable(_) => Opcode::SetComputeRootDescriptorTable,
            AnyCall::SetGraphicsRootDescriptorTable(_) => Opcode::SetGraphicsRootDescriptorTable,
            AnyCall::SetComputeRoot32BitConstant(_) => Opcode::SetComputeRoot32BitConstant,
            AnyCall::SetGraphicsRoot32BitConstant(_) => Opcode::SetGraphicsRoot32BitConstant,
            AnyCall::SetComputeRootConstantBufferView(_) => Opcode::SetComputeRootConstantBufferView,
            AnyCall::SetGraphicsRootConstantBufferView(_) => Opcode::SetGraphicsRootConstantBufferView,
            AnyCall::SetComputeRootShaderResourceView(_) => Opcode::SetComputeRootShaderResourceView,
            AnyCall::SetGraphicsRootShaderResourceView(_) => Opcode::SetGraphicsRootShaderResourceView,
            AnyCall::SetComputeRootUnorderedAccessView(_) => Opcode::SetComputeRootUnorderedAccessView,
            AnyCall::SetGraphicsRootUnorderedAccessView(_) => Opcode::SetGraphicsRootUnorderedAccessView,
            AnyCall::IASetIndexBuffer(_) => Opcode::IASetIndexBuffer,
            AnyCall::ExecuteIndirect(_) => Opcode::ExecuteIndirect,
            AnyCall::CopyMemoryToMemoryX(_) => Opcode::CopyMemoryToMemoryX,
            AnyCall::OMSetDepthBoundsX(_) => Opcode::OMSetDepthBoundsX,
            AnyCall::Write32BitValueBottomOfPipeX(_) => Opcode::Write32BitValueBottomOfPipeX,
            AnyCall::Write64BitValueBottomOfPipeX(_) => Opcode::Write64BitValueBottomOfPipeX,
            AnyCall::Wait32BitValueX(_) => Opcode::Wait32BitValueX,
            AnyCall::Wait64BitValueX(_) => Opcode::Wait64BitValueX,
            AnyCall::SetPixelShaderDepthForceZOrderX(_) => Opcode::SetPixelShaderDepthForceZOrderX,
            AnyCall::DriverHintX(_) => Opcode::DriverHintX,
            AnyCall::RSSetShadingRate(_) => Opcode::RSSetShadingRate,
            AnyCall::SyncTopOfPipeX(_) => Opcode::SyncTopOfPipeX,
            AnyCall::SyncBottomOfPipeX(_) => Opcode::SyncBottomOfPipeX,
            AnyCall::OMSetSampleMaskX(_) => Opcode::OMSetSampleMaskX,
            AnyCall::AllocateFromCommandAllocatorX(_) => Opcode::AllocateFromCommandAllocatorX,
            AnyCall::Unimplemented(_) => Opcode::Unimplemented,
            AnyCall::SetDescriptorHeaps(_) => Opcode::SetDescriptorHeaps,
            AnyCall::IASetVertexBuffers(_) => Opcode::IASetVertexBuffers,
            AnyCall::CopyTextureRegion(_) => Opcode::CopyTextureRegion,
            AnyCall::CopyTextureRegionX(_) => Opcode::CopyTextureRegionX,
            AnyCall::Signal(_) => Opcode::Signal,
            AnyCall::Wait(_) => Opcode::Wait,
            AnyCall::Reserve(_) => Opcode::Reserve,
            AnyCall::Release(_) => Opcode::Release,
            AnyCall::AllocPages(_) => Opcode::AllocPages,
            AnyCall::FreePages(_) => Opcode::FreePages,
            AnyCall::UnmapPages(_) => Opcode::UnmapPages,
            AnyCall::MapAlias(_) => Opcode::MapAlias,
            AnyCall::MemSync(_) => Opcode::MemSync,
            AnyCall::CreateQueue(_) => Opcode::CreateQueue,
            AnyCall::CreateAllocator(_) => Opcode::CreateAllocator,
            AnyCall::CreateList(_) => Opcode::CreateList,
            AnyCall::CreateHeap(_) => Opcode::CreateHeap,
            AnyCall::CreateResource(_) => Opcode::CreateResource,
            AnyCall::CreateDescriptorHeap(_) => Opcode::CreateDescriptorHeap,
            AnyCall::CreateQueryHeap(_) => Opcode::CreateQueryHeap,
            AnyCall::CreateFence(_) => Opcode::CreateFence,
            AnyCall::RegisterPagePool(_) => Opcode::RegisterPagePool,
            AnyCall::UnregisterPagePool(_) => Opcode::UnregisterPagePool,
            AnyCall::ReleaseObject(_) => Opcode::ReleaseObject,
            AnyCall::DefineShape(_) => Opcode::DefineShape,
            AnyCall::CaptureStart(_) => Opcode::CaptureStart,
            AnyCall::CaptureEnd(_) => Opcode::CaptureEnd,
            AnyCall::RSSetViewports(_) => Opcode::RSSetViewports,
            AnyCall::RSSetScissorRects(_) => Opcode::RSSetScissorRects,
            AnyCall::ResourceBarrier(_) => Opcode::ResourceBarrier,
            AnyCall::SetComputeRoot32BitConstants(_) => Opcode::SetComputeRoot32BitConstants,
            AnyCall::SetGraphicsRoot32BitConstants(_) => Opcode::SetGraphicsRoot32BitConstants,
            AnyCall::OMSetRenderTargets(_) => Opcode::OMSetRenderTargets,
            AnyCall::ClearDepthStencilView(_) => Opcode::ClearDepthStencilView,
            AnyCall::ClearRenderTargetView(_) => Opcode::ClearRenderTargetView,
            AnyCall::Barrier(_) => Opcode::Barrier,
            AnyCall::Execute(_) => Opcode::Execute,
            AnyCall::Present(_) => Opcode::Present,
            AnyCall::PresentPlanes(_) => Opcode::PresentPlanes,
            AnyCall::CopyPageMappings(_) => Opcode::CopyPageMappings,
            AnyCall::MapPages(_) => Opcode::MapPages,
            AnyCall::MapScatter(_) => Opcode::MapScatter,
            AnyCall::CreateRootSignature(_) => Opcode::CreateRootSignature,
            AnyCall::CreateCommandSignature(_) => Opcode::CreateCommandSignature,
            AnyCall::CreatePipeline(_) => Opcode::CreatePipeline,
            AnyCall::DefineView(_) => Opcode::DefineView,
        }
    }

    /// The decoded layout, for printing.
    pub fn inner(&self) -> &dyn core::fmt::Debug {
        match self {
            AnyCall::Close(c) => c,
            AnyCall::Reset(c) => c,
            AnyCall::ResetX(c) => c,
            AnyCall::DrawInstanced(c) => c,
            AnyCall::DrawIndexedInstanced(c) => c,
            AnyCall::Dispatch(c) => c,
            AnyCall::DispatchX(c) => c,
            AnyCall::DispatchMesh(c) => c,
            AnyCall::DispatchMeshX(c) => c,
            AnyCall::CopyBufferRegion(c) => c,
            AnyCall::CopyResource(c) => c,
            AnyCall::CopyResourceX(c) => c,
            AnyCall::ResolveSubresource(c) => c,
            AnyCall::IASetPrimitiveTopology(c) => c,
            AnyCall::OMSetBlendFactor(c) => c,
            AnyCall::OMSetStencilRef(c) => c,
            AnyCall::SetPipelineState(c) => c,
            AnyCall::BeginQuery(c) => c,
            AnyCall::EndQuery(c) => c,
            AnyCall::ResolveQueryData(c) => c,
            AnyCall::SetComputeRootSignature(c) => c,
            AnyCall::SetGraphicsRootSignature(c) => c,
            AnyCall::SetComputeRootDescriptorTable(c) => c,
            AnyCall::SetGraphicsRootDescriptorTable(c) => c,
            AnyCall::SetComputeRoot32BitConstant(c) => c,
            AnyCall::SetGraphicsRoot32BitConstant(c) => c,
            AnyCall::SetComputeRootConstantBufferView(c) => c,
            AnyCall::SetGraphicsRootConstantBufferView(c) => c,
            AnyCall::SetComputeRootShaderResourceView(c) => c,
            AnyCall::SetGraphicsRootShaderResourceView(c) => c,
            AnyCall::SetComputeRootUnorderedAccessView(c) => c,
            AnyCall::SetGraphicsRootUnorderedAccessView(c) => c,
            AnyCall::IASetIndexBuffer(c) => c,
            AnyCall::ExecuteIndirect(c) => c,
            AnyCall::CopyMemoryToMemoryX(c) => c,
            AnyCall::OMSetDepthBoundsX(c) => c,
            AnyCall::Write32BitValueBottomOfPipeX(c) => c,
            AnyCall::Write64BitValueBottomOfPipeX(c) => c,
            AnyCall::Wait32BitValueX(c) => c,
            AnyCall::Wait64BitValueX(c) => c,
            AnyCall::SetPixelShaderDepthForceZOrderX(c) => c,
            AnyCall::DriverHintX(c) => c,
            AnyCall::RSSetShadingRate(c) => c,
            AnyCall::SyncTopOfPipeX(c) => c,
            AnyCall::SyncBottomOfPipeX(c) => c,
            AnyCall::OMSetSampleMaskX(c) => c,
            AnyCall::AllocateFromCommandAllocatorX(c) => c,
            AnyCall::Unimplemented(c) => c,
            AnyCall::SetDescriptorHeaps(c) => c,
            AnyCall::IASetVertexBuffers(c) => c,
            AnyCall::CopyTextureRegion(c) => c,
            AnyCall::CopyTextureRegionX(c) => c,
            AnyCall::Signal(c) => c,
            AnyCall::Wait(c) => c,
            AnyCall::Reserve(c) => c,
            AnyCall::Release(c) => c,
            AnyCall::AllocPages(c) => c,
            AnyCall::FreePages(c) => c,
            AnyCall::UnmapPages(c) => c,
            AnyCall::MapAlias(c) => c,
            AnyCall::MemSync(c) => c,
            AnyCall::CreateQueue(c) => c,
            AnyCall::CreateAllocator(c) => c,
            AnyCall::CreateList(c) => c,
            AnyCall::CreateHeap(c) => c,
            AnyCall::CreateResource(c) => c,
            AnyCall::CreateDescriptorHeap(c) => c,
            AnyCall::CreateQueryHeap(c) => c,
            AnyCall::CreateFence(c) => c,
            AnyCall::RegisterPagePool(c) => c,
            AnyCall::UnregisterPagePool(c) => c,
            AnyCall::ReleaseObject(c) => c,
            AnyCall::DefineShape(c) => c,
            AnyCall::CaptureStart(c) => c,
            AnyCall::CaptureEnd(c) => c,
            AnyCall::RSSetViewports(c) => c,
            AnyCall::RSSetScissorRects(c) => c,
            AnyCall::ResourceBarrier(c) => c,
            AnyCall::SetComputeRoot32BitConstants(c) => c,
            AnyCall::SetGraphicsRoot32BitConstants(c) => c,
            AnyCall::OMSetRenderTargets(c) => c,
            AnyCall::ClearDepthStencilView(c) => c,
            AnyCall::ClearRenderTargetView(c) => c,
            AnyCall::Barrier(c) => c,
            AnyCall::Execute(c) => c,
            AnyCall::Present(c) => c,
            AnyCall::PresentPlanes(c) => c,
            AnyCall::CopyPageMappings(c) => c,
            AnyCall::MapPages(c) => c,
            AnyCall::MapScatter(c) => c,
            AnyCall::CreateRootSignature(c) => c,
            AnyCall::CreateCommandSignature(c) => c,
            AnyCall::CreatePipeline(c) => c,
            AnyCall::DefineView(c) => c,
        }
    }

    /// Calls `f` with every object id the arguments name.
    pub fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        match self {
            AnyCall::Close(c) => c.objects(f),
            AnyCall::Reset(c) => c.objects(f),
            AnyCall::ResetX(c) => c.objects(f),
            AnyCall::DrawInstanced(c) => c.objects(f),
            AnyCall::DrawIndexedInstanced(c) => c.objects(f),
            AnyCall::Dispatch(c) => c.objects(f),
            AnyCall::DispatchX(c) => c.objects(f),
            AnyCall::DispatchMesh(c) => c.objects(f),
            AnyCall::DispatchMeshX(c) => c.objects(f),
            AnyCall::CopyBufferRegion(c) => c.objects(f),
            AnyCall::CopyResource(c) => c.objects(f),
            AnyCall::CopyResourceX(c) => c.objects(f),
            AnyCall::ResolveSubresource(c) => c.objects(f),
            AnyCall::IASetPrimitiveTopology(c) => c.objects(f),
            AnyCall::OMSetBlendFactor(c) => c.objects(f),
            AnyCall::OMSetStencilRef(c) => c.objects(f),
            AnyCall::SetPipelineState(c) => c.objects(f),
            AnyCall::BeginQuery(c) => c.objects(f),
            AnyCall::EndQuery(c) => c.objects(f),
            AnyCall::ResolveQueryData(c) => c.objects(f),
            AnyCall::SetComputeRootSignature(c) => c.objects(f),
            AnyCall::SetGraphicsRootSignature(c) => c.objects(f),
            AnyCall::SetComputeRootDescriptorTable(c) => c.objects(f),
            AnyCall::SetGraphicsRootDescriptorTable(c) => c.objects(f),
            AnyCall::SetComputeRoot32BitConstant(c) => c.objects(f),
            AnyCall::SetGraphicsRoot32BitConstant(c) => c.objects(f),
            AnyCall::SetComputeRootConstantBufferView(c) => c.objects(f),
            AnyCall::SetGraphicsRootConstantBufferView(c) => c.objects(f),
            AnyCall::SetComputeRootShaderResourceView(c) => c.objects(f),
            AnyCall::SetGraphicsRootShaderResourceView(c) => c.objects(f),
            AnyCall::SetComputeRootUnorderedAccessView(c) => c.objects(f),
            AnyCall::SetGraphicsRootUnorderedAccessView(c) => c.objects(f),
            AnyCall::IASetIndexBuffer(c) => c.objects(f),
            AnyCall::ExecuteIndirect(c) => c.objects(f),
            AnyCall::CopyMemoryToMemoryX(c) => c.objects(f),
            AnyCall::OMSetDepthBoundsX(c) => c.objects(f),
            AnyCall::Write32BitValueBottomOfPipeX(c) => c.objects(f),
            AnyCall::Write64BitValueBottomOfPipeX(c) => c.objects(f),
            AnyCall::Wait32BitValueX(c) => c.objects(f),
            AnyCall::Wait64BitValueX(c) => c.objects(f),
            AnyCall::SetPixelShaderDepthForceZOrderX(c) => c.objects(f),
            AnyCall::DriverHintX(c) => c.objects(f),
            AnyCall::RSSetShadingRate(c) => c.objects(f),
            AnyCall::SyncTopOfPipeX(c) => c.objects(f),
            AnyCall::SyncBottomOfPipeX(c) => c.objects(f),
            AnyCall::OMSetSampleMaskX(c) => c.objects(f),
            AnyCall::AllocateFromCommandAllocatorX(c) => c.objects(f),
            AnyCall::Unimplemented(c) => c.objects(f),
            AnyCall::SetDescriptorHeaps(c) => c.objects(f),
            AnyCall::IASetVertexBuffers(c) => c.objects(f),
            AnyCall::CopyTextureRegion(c) => c.objects(f),
            AnyCall::CopyTextureRegionX(c) => c.objects(f),
            AnyCall::Signal(c) => c.objects(f),
            AnyCall::Wait(c) => c.objects(f),
            AnyCall::Reserve(c) => c.objects(f),
            AnyCall::Release(c) => c.objects(f),
            AnyCall::AllocPages(c) => c.objects(f),
            AnyCall::FreePages(c) => c.objects(f),
            AnyCall::UnmapPages(c) => c.objects(f),
            AnyCall::MapAlias(c) => c.objects(f),
            AnyCall::MemSync(c) => c.objects(f),
            AnyCall::CreateQueue(c) => c.objects(f),
            AnyCall::CreateAllocator(c) => c.objects(f),
            AnyCall::CreateList(c) => c.objects(f),
            AnyCall::CreateHeap(c) => c.objects(f),
            AnyCall::CreateResource(c) => c.objects(f),
            AnyCall::CreateDescriptorHeap(c) => c.objects(f),
            AnyCall::CreateQueryHeap(c) => c.objects(f),
            AnyCall::CreateFence(c) => c.objects(f),
            AnyCall::RegisterPagePool(c) => c.objects(f),
            AnyCall::UnregisterPagePool(c) => c.objects(f),
            AnyCall::ReleaseObject(c) => c.objects(f),
            AnyCall::DefineShape(c) => c.objects(f),
            AnyCall::CaptureStart(c) => c.objects(f),
            AnyCall::CaptureEnd(c) => c.objects(f),
            AnyCall::RSSetViewports(c) => c.objects(f),
            AnyCall::RSSetScissorRects(c) => c.objects(f),
            AnyCall::ResourceBarrier(c) => c.objects(f),
            AnyCall::SetComputeRoot32BitConstants(c) => c.objects(f),
            AnyCall::SetGraphicsRoot32BitConstants(c) => c.objects(f),
            AnyCall::OMSetRenderTargets(c) => c.objects(f),
            AnyCall::ClearDepthStencilView(c) => c.objects(f),
            AnyCall::ClearRenderTargetView(c) => c.objects(f),
            AnyCall::Barrier(c) => c.objects(f),
            AnyCall::Execute(c) => c.objects(f),
            AnyCall::Present(c) => c.objects(f),
            AnyCall::PresentPlanes(c) => c.objects(f),
            AnyCall::CopyPageMappings(c) => c.objects(f),
            AnyCall::MapPages(c) => c.objects(f),
            AnyCall::MapScatter(c) => c.objects(f),
            AnyCall::CreateRootSignature(c) => c.objects(f),
            AnyCall::CreateCommandSignature(c) => c.objects(f),
            AnyCall::CreatePipeline(c) => c.objects(f),
            AnyCall::DefineView(c) => c.objects(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_opcode_has_one_layout() {
        let mut covered: std::vec::Vec<u16> = AnyCall::COVERED.iter().map(|o| *o as u16).collect();
        covered.sort_unstable();
        let mut all: std::vec::Vec<u16> = Opcode::ALL.iter().map(|o| *o as u16).collect();
        all.sort_unstable();
        assert_eq!(covered, all);
    }
}
