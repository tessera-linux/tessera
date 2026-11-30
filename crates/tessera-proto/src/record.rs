//! The call record: a header word followed by argument words (architecture section 6.1 and 6.2).
//!
//! A record is `1 + n` words of 8 bytes. The header holds the opcode, the length of the whole record
//! in words (header included) and the id of the object the call is made on. The shim appends records to
//! a buffer that belongs to a list or a queue; the renderer walks the buffer with [`RecordReader`].
//!
//! The opcode space has six classes, told apart by the raw value (see [`OpClass`]): recorded command-list
//! methods,
//! queue-level records, memory records, object creation records, descriptor view definitions and
//! markers. The meaning of every argument word is fixed per opcode by a typed layout: list methods in
//! [`crate::calls`], queue records in [`crate::queue`], memory records in [`crate::memory`], creation
//! records in [`crate::create`], views in [`crate::views`]. `docs/trace-format.md` is the specification.

use crate::calls::Call;
use crate::pack::ArgWriter;
use crate::object::ObjectId;
use core::fmt;

/// The largest record length the header can express, in words.
pub const MAX_RECORD_WORDS: usize = u16::MAX as usize;

/// Raw opcode values are below this limit. It sizes the dense index table.
pub const RAW_OPCODE_LIMIT: usize = 0x0600;

macro_rules! opcodes {
    ($($(#[$m:meta])* $name:ident = $val:literal,)*) => {
        /// What a record asks for. Raw values: 0 is never valid; `0x0010` to `0x00ff` are command-list
        /// methods in table order; `0x0100` to `0x01ff` are queue-level records; `0x0200` to `0x02ff`
        /// memory records; `0x0300` to `0x03ff` object creation; `0x0400` to `0x04ff` descriptor view
        /// definitions; `0x0500` to `0x05ff` markers.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u16)]
        pub enum Opcode {
            $($(#[$m])* $name = $val,)*
        }

        impl Opcode {
            /// Every opcode, in declaration order.
            pub const ALL: &'static [Opcode] = &[$(Opcode::$name,)*];

            /// The opcode with raw value `v`, or `None`.
            pub const fn from_u16(v: u16) -> Option<Opcode> {
                match v {
                    $($val => Some(Opcode::$name),)*
                    _ => None,
                }
            }

            /// The name of the opcode as written in the enum.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Opcode::$name => stringify!($name),)*
                }
            }
        }
    };
}

opcodes! {
    /// `Close`, slot at byte offset 0x0048 of the list table. Layout: [`crate::calls::Close`].
    Close = 0x0010,
    /// `Reset`, slot at byte offset 0x0050 of the list table. Layout: [`crate::calls::Reset`].
    Reset = 0x0011,
    /// `DrawInstanced`, slot at byte offset 0x0060 of the list table. Layout: [`crate::calls::DrawInstanced`].
    DrawInstanced = 0x0012,
    /// `DrawIndexedInstanced`, slot at byte offset 0x0068 of the list table. Layout: [`crate::calls::DrawIndexedInstanced`].
    DrawIndexedInstanced = 0x0013,
    /// `Dispatch`, slot at byte offset 0x0070 of the list table. Layout: [`crate::calls::Dispatch`].
    Dispatch = 0x0014,
    /// `CopyBufferRegion`, slot at byte offset 0x0078 of the list table. Layout: [`crate::calls::CopyBufferRegion`].
    CopyBufferRegion = 0x0015,
    /// `CopyTextureRegion`, slot at byte offset 0x0080 of the list table. Layout: [`crate::calls::CopyTextureRegion`].
    CopyTextureRegion = 0x0016,
    /// `CopyResource`, slot at byte offset 0x0088 of the list table. Layout: [`crate::calls::CopyResource`].
    CopyResource = 0x0017,
    /// `ResolveSubresource`, slot at byte offset 0x0098 of the list table. Layout: [`crate::calls::ResolveSubresource`].
    ResolveSubresource = 0x0018,
    /// `IASetPrimitiveTopology`, slot at byte offset 0x00a0 of the list table. Layout: [`crate::calls::IASetPrimitiveTopology`].
    IASetPrimitiveTopology = 0x0019,
    /// `RSSetViewports`, slot at byte offset 0x00a8 of the list table. Layout: [`crate::calls::RSSetViewports`].
    RSSetViewports = 0x001a,
    /// `RSSetScissorRects`, slot at byte offset 0x00b0 of the list table. Layout: [`crate::calls::RSSetScissorRects`].
    RSSetScissorRects = 0x001b,
    /// `OMSetBlendFactor`, slot at byte offset 0x00b8 of the list table. Layout: [`crate::calls::OMSetBlendFactor`].
    OMSetBlendFactor = 0x001c,
    /// `OMSetStencilRef`, slot at byte offset 0x00c0 of the list table. Layout: [`crate::calls::OMSetStencilRef`].
    OMSetStencilRef = 0x001d,
    /// `SetPipelineState`, slot at byte offset 0x00c8 of the list table. Layout: [`crate::calls::SetPipelineState`].
    SetPipelineState = 0x001e,
    /// `ResourceBarrier`, slot at byte offset 0x00d0 of the list table. Layout: [`crate::calls::ResourceBarrier`].
    ResourceBarrier = 0x001f,
    /// `BeginQuery`, slot at byte offset 0x00e0 of the list table. Layout: [`crate::calls::BeginQuery`].
    BeginQuery = 0x0020,
    /// `EndQuery`, slot at byte offset 0x00e8 of the list table. Layout: [`crate::calls::EndQuery`].
    EndQuery = 0x0021,
    /// `ResolveQueryData`, slot at byte offset 0x00f0 of the list table. Layout: [`crate::calls::ResolveQueryData`].
    ResolveQueryData = 0x0022,
    /// `SetDescriptorHeaps`, slot at byte offset 0x0100 of the list table. Layout: [`crate::calls::SetDescriptorHeaps`].
    SetDescriptorHeaps = 0x0023,
    /// `SetComputeRootSignature`, slot at byte offset 0x0108 of the list table. Layout: [`crate::calls::SetComputeRootSignature`].
    SetComputeRootSignature = 0x0024,
    /// `SetGraphicsRootSignature`, slot at byte offset 0x0110 of the list table. Layout: [`crate::calls::SetGraphicsRootSignature`].
    SetGraphicsRootSignature = 0x0025,
    /// `SetComputeRootDescriptorTable`, slot at byte offset 0x0118 of the list table. Layout: [`crate::calls::SetComputeRootDescriptorTable`].
    SetComputeRootDescriptorTable = 0x0026,
    /// `SetGraphicsRootDescriptorTable`, slot at byte offset 0x0120 of the list table. Layout: [`crate::calls::SetGraphicsRootDescriptorTable`].
    SetGraphicsRootDescriptorTable = 0x0027,
    /// `SetComputeRoot32BitConstant`, slot at byte offset 0x0128 of the list table. Layout: [`crate::calls::SetComputeRoot32BitConstant`].
    SetComputeRoot32BitConstant = 0x0028,
    /// `SetGraphicsRoot32BitConstant`, slot at byte offset 0x0130 of the list table. Layout: [`crate::calls::SetGraphicsRoot32BitConstant`].
    SetGraphicsRoot32BitConstant = 0x0029,
    /// `SetComputeRoot32BitConstants`, slot at byte offset 0x0138 of the list table. Layout: [`crate::calls::SetComputeRoot32BitConstants`].
    SetComputeRoot32BitConstants = 0x002a,
    /// `SetGraphicsRoot32BitConstants`, slot at byte offset 0x0140 of the list table. Layout: [`crate::calls::SetGraphicsRoot32BitConstants`].
    SetGraphicsRoot32BitConstants = 0x002b,
    /// `SetComputeRootConstantBufferView`, slot at byte offset 0x0148 of the list table. Layout: [`crate::calls::SetComputeRootConstantBufferView`].
    SetComputeRootConstantBufferView = 0x002c,
    /// `SetGraphicsRootConstantBufferView`, slot at byte offset 0x0150 of the list table. Layout: [`crate::calls::SetGraphicsRootConstantBufferView`].
    SetGraphicsRootConstantBufferView = 0x002d,
    /// `SetComputeRootShaderResourceView`, slot at byte offset 0x0158 of the list table. Layout: [`crate::calls::SetComputeRootShaderResourceView`].
    SetComputeRootShaderResourceView = 0x002e,
    /// `SetGraphicsRootShaderResourceView`, slot at byte offset 0x0160 of the list table. Layout: [`crate::calls::SetGraphicsRootShaderResourceView`].
    SetGraphicsRootShaderResourceView = 0x002f,
    /// `SetComputeRootUnorderedAccessView`, slot at byte offset 0x0168 of the list table. Layout: [`crate::calls::SetComputeRootUnorderedAccessView`].
    SetComputeRootUnorderedAccessView = 0x0030,
    /// `SetGraphicsRootUnorderedAccessView`, slot at byte offset 0x0170 of the list table. Layout: [`crate::calls::SetGraphicsRootUnorderedAccessView`].
    SetGraphicsRootUnorderedAccessView = 0x0031,
    /// `IASetIndexBuffer`, slot at byte offset 0x0178 of the list table. Layout: [`crate::calls::IASetIndexBuffer`].
    IASetIndexBuffer = 0x0032,
    /// `IASetVertexBuffers`, slot at byte offset 0x0180 of the list table. Layout: [`crate::calls::IASetVertexBuffers`].
    IASetVertexBuffers = 0x0033,
    /// `OMSetRenderTargets`, slot at byte offset 0x0190 of the list table. Layout: [`crate::calls::OMSetRenderTargets`].
    OMSetRenderTargets = 0x0034,
    /// `ClearDepthStencilView`, slot at byte offset 0x0198 of the list table. Layout: [`crate::calls::ClearDepthStencilView`].
    ClearDepthStencilView = 0x0035,
    /// `ClearRenderTargetView`, slot at byte offset 0x01a0 of the list table. Layout: [`crate::calls::ClearRenderTargetView`].
    ClearRenderTargetView = 0x0036,
    /// `ExecuteIndirect`, slot at byte offset 0x01e8 of the list table. Layout: [`crate::calls::ExecuteIndirect`].
    ExecuteIndirect = 0x0037,
    /// `CopyMemoryToMemoryX`, slot at byte offset 0x01f0 of the list table. Layout: [`crate::calls::CopyMemoryToMemoryX`].
    CopyMemoryToMemoryX = 0x0038,
    /// `OMSetDepthBoundsX`, slot at byte offset 0x0230 of the list table. Layout: [`crate::calls::OMSetDepthBoundsX`].
    OMSetDepthBoundsX = 0x0039,
    /// `Write32BitValueBottomOfPipeX`, slot at byte offset 0x0238 of the list table. Layout: [`crate::calls::Write32BitValueBottomOfPipeX`].
    Write32BitValueBottomOfPipeX = 0x003a,
    /// `Write64BitValueBottomOfPipeX`, slot at byte offset 0x0240 of the list table. Layout: [`crate::calls::Write64BitValueBottomOfPipeX`].
    Write64BitValueBottomOfPipeX = 0x003b,
    /// `Wait32BitValueX`, slot at byte offset 0x0248 of the list table. Layout: [`crate::calls::Wait32BitValueX`].
    Wait32BitValueX = 0x003c,
    /// `Wait64BitValueX`, slot at byte offset 0x0250 of the list table. Layout: [`crate::calls::Wait64BitValueX`].
    Wait64BitValueX = 0x003d,
    /// `SetPixelShaderDepthForceZOrderX`, slot at byte offset 0x0258 of the list table. Layout: [`crate::calls::SetPixelShaderDepthForceZOrderX`].
    SetPixelShaderDepthForceZOrderX = 0x003e,
    /// `DispatchX`, slot at byte offset 0x0280 of the list table. Layout: [`crate::calls::DispatchX`].
    DispatchX = 0x003f,
    /// `CopyTextureRegionX`, slot at byte offset 0x02a8 of the list table. Layout: [`crate::calls::CopyTextureRegionX`].
    CopyTextureRegionX = 0x0040,
    /// `CopyResourceX`, slot at byte offset 0x02b0 of the list table. Layout: [`crate::calls::CopyResourceX`].
    CopyResourceX = 0x0041,
    /// `DispatchMeshX`, slot at byte offset 0x0320 of the list table. Layout: [`crate::calls::DispatchMeshX`].
    DispatchMeshX = 0x0042,
    /// `DriverHintX`, slot at byte offset 0x0328 of the list table. Layout: [`crate::calls::DriverHintX`].
    DriverHintX = 0x0043,
    /// `RSSetShadingRate`, slot at byte offset 0x03f0 of the list table. Layout: [`crate::calls::RSSetShadingRate`].
    RSSetShadingRate = 0x0044,
    /// `DispatchMesh`, slot at byte offset 0x0408 of the list table. Layout: [`crate::calls::DispatchMesh`].
    DispatchMesh = 0x0045,
    /// `SyncTopOfPipeX`, slot at byte offset 0x0418 of the list table. Layout: [`crate::calls::SyncTopOfPipeX`].
    SyncTopOfPipeX = 0x0046,
    /// `SyncBottomOfPipeX`, slot at byte offset 0x0420 of the list table. Layout: [`crate::calls::SyncBottomOfPipeX`].
    SyncBottomOfPipeX = 0x0047,
    /// `ResetX`, slot at byte offset 0x0458 of the list table. Layout: [`crate::calls::ResetX`].
    ResetX = 0x0048,
    /// `OMSetSampleMaskX`, slot at byte offset 0x0470 of the list table. Layout: [`crate::calls::OMSetSampleMaskX`].
    OMSetSampleMaskX = 0x0049,
    /// `Barrier`, slot at byte offset 0x0490 of the list table. Layout: [`crate::calls::Barrier`].
    Barrier = 0x004a,
    /// `AllocateFromCommandAllocatorX`, slot at byte offset 0x04a0 of the list table. Layout: [`crate::calls::AllocateFromCommandAllocatorX`].
    AllocateFromCommandAllocatorX = 0x004b,
    /// A list slot that VIctory does not fill was called. Not a method: a note that the replay is missing a call here. Layout: [`crate::calls::Unimplemented`].
    Unimplemented = 0x004c,
    /// A queue executes recordings. Layout: [`crate::queue::Execute`].
    Execute = 0x0100,
    /// A queue presents; it ends a frame. Layout: [`crate::queue::Present`].
    Present = 0x0101,
    /// A queue signals a fence. Layout: [`crate::queue::Signal`].
    Signal = 0x0102,
    /// A queue waits on a fence. Layout: [`crate::queue::Wait`].
    Wait = 0x0103,
    /// The console's `CopyPageMappingsBatchX`, as the title passed it; informational, the effect is in the `MapAlias` records. Layout: [`crate::queue::CopyPageMappings`].
    CopyPageMappings = 0x0104,
    /// A queue presents with the retail plane parameters (source view rects, placement, color space, scale filter, flags); it ends a frame. Layout: [`crate::queue::PresentPlanes`].
    PresentPlanes = 0x0105,
    /// The title maps physical pages at an address. Layout: [`crate::memory::MapPages`].
    MapPages = 0x0200,
    /// The title unmaps pages. Layout: [`crate::memory::UnmapPages`].
    UnmapPages = 0x0201,
    /// The title allocates physical pages. Layout: [`crate::memory::AllocPages`].
    AllocPages = 0x0202,
    /// The title frees physical pages. Layout: [`crate::memory::FreePages`].
    FreePages = 0x0203,
    /// Address space or private memory comes into existence. Layout: [`crate::memory::Reserve`].
    Reserve = 0x0204,
    /// Address space goes away. Layout: [`crate::memory::Release`].
    Release = 0x0205,
    /// The title maps one page at each of several addresses. Layout: [`crate::memory::MapScatter`].
    MapScatter = 0x0206,
    /// The pages shown at one address are shown at another too. Layout: [`crate::memory::MapAlias`].
    MapAlias = 0x0207,
    /// Apply the page data of an epoch here. Layout: [`crate::memory::MemSync`].
    MemSync = 0x0208,
    /// A queue was created. Layout: [`crate::create::CreateQueue`].
    CreateQueue = 0x0300,
    /// A command allocator was created. Layout: [`crate::create::CreateAllocator`].
    CreateAllocator = 0x0301,
    /// A command list was created. Layout: [`crate::create::CreateList`].
    CreateList = 0x0302,
    /// A memory heap was created. Layout: [`crate::create::CreateHeap`].
    CreateHeap = 0x0303,
    /// A resource was created. Layout: [`crate::create::CreateResource`].
    CreateResource = 0x0304,
    /// A descriptor heap was created. Layout: [`crate::create::CreateDescriptorHeap`].
    CreateDescriptorHeap = 0x0305,
    /// A query heap was created. Layout: [`crate::create::CreateQueryHeap`].
    CreateQueryHeap = 0x0306,
    /// A fence was created. Layout: [`crate::create::CreateFence`].
    CreateFence = 0x0307,
    /// A root signature was created. Layout: [`crate::create::CreateRootSignature`].
    CreateRootSignature = 0x0308,
    /// A command signature was created. Layout: [`crate::create::CreateCommandSignature`].
    CreateCommandSignature = 0x0309,
    /// A pipeline state object was created. Layout: [`crate::create::CreatePipeline`].
    CreatePipeline = 0x030a,
    /// The title dropped its last reference to the object named in the header. No arguments.
    ReleaseObject = 0x030b,
    /// `RegisterPagePoolX`. Layout: [`crate::create::RegisterPagePool`].
    RegisterPagePool = 0x030c,
    /// `UnregisterPagePoolX`. Layout: [`crate::create::UnregisterPagePool`].
    UnregisterPagePool = 0x030d,
    /// A descriptor view table entry. Layout: [`crate::views::DefineView`].
    DefineView = 0x0400,
    /// A shape of placed views. Layout: [`crate::views::DefineShape`].
    DefineShape = 0x0401,
    /// Everything before this record is state; everything after is the recorded window. Layout: [`crate::views::CaptureStart`].
    CaptureStart = 0x0500,
    /// The recorded window ends. No arguments.
    CaptureEnd = 0x0501,
}

const fn build_dense() -> [u16; RAW_OPCODE_LIMIT] {
    let mut t = [u16::MAX; RAW_OPCODE_LIMIT];
    let mut i = 0;
    while i < Opcode::ALL.len() {
        t[Opcode::ALL[i] as usize] = i as u16;
        i += 1;
    }
    t
}

static DENSE: [u16; RAW_OPCODE_LIMIT] = build_dense();

/// The class of an opcode, from its raw value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpClass {
    /// A command-list method; these records live in a list recording's stream.
    List,
    /// A queue-level record; timeline only.
    Queue,
    /// A memory record; timeline only.
    Memory,
    /// An object creation or release record; timeline only.
    Object,
    /// A descriptor view definition; timeline only.
    View,
    /// A marker; timeline only.
    Marker,
}

impl Opcode {
    /// The class of this opcode.
    pub const fn class(self) -> OpClass {
        match (self as u16) >> 8 {
            0 => OpClass::List,
            1 => OpClass::Queue,
            2 => OpClass::Memory,
            3 => OpClass::Object,
            4 => OpClass::View,
            _ => OpClass::Marker,
        }
    }

    /// True for the opcodes that draw with a direct call (plain and mesh draws).
    pub const fn is_draw(self) -> bool {
        matches!(
            self,
            Opcode::DrawInstanced | Opcode::DrawIndexedInstanced | Opcode::DispatchMesh | Opcode::DispatchMeshX
        )
    }

    /// True for the opcodes that dispatch compute work directly.
    pub const fn is_dispatch(self) -> bool {
        matches!(self, Opcode::Dispatch | Opcode::DispatchX)
    }

    /// A number below [`Opcode::ALL`]`.len()`, unique per opcode, for indexing counter arrays.
    pub const fn dense_index(self) -> usize {
        DENSE[self as usize] as usize
    }

    /// True for the opcodes that are command-list methods.
    pub const fn is_list_call(self) -> bool {
        (self as u16) < 0x0100
    }

    /// True for the records that end a frame: the present forms.
    pub const fn is_present(self) -> bool {
        matches!(self, Opcode::Present | Opcode::PresentPlanes)
    }

    /// True for the opcodes that draw or dispatch.
    pub const fn is_draw_or_dispatch(self) -> bool {
        matches!(
            self,
            Opcode::DrawInstanced
                | Opcode::DrawIndexedInstanced
                | Opcode::Dispatch
                | Opcode::DispatchX
                | Opcode::DispatchMesh
                | Opcode::DispatchMeshX
                | Opcode::ExecuteIndirect
        )
    }
}

/// The header word of a record. It is 8 bytes: opcode (2), length in words (2), object id (4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RecordHeader {
    /// The raw opcode; see [`Opcode::from_u16`].
    pub opcode: u16,
    /// The length of the whole record in 8-byte words, header included. At least 1.
    pub words: u16,
    /// The object the call is made on.
    pub object: ObjectId,
}

impl RecordHeader {
    /// Packs the header into one word: opcode in bits 0 to 15, length in 16 to 31, object in 32 to 63.
    pub const fn to_word(self) -> u64 {
        (self.opcode as u64) | ((self.words as u64) << 16) | ((self.object.0 as u64) << 32)
    }

    /// The inverse of [`RecordHeader::to_word`].
    pub const fn from_word(w: u64) -> Self {
        RecordHeader {
            opcode: w as u16,
            words: (w >> 16) as u16,
            object: ObjectId((w >> 32) as u32),
        }
    }
}

/// Why a record could not be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteError {
    /// The buffer has fewer free words than the record needs.
    Full {
        /// Words the record needs.
        needed: usize,
        /// Words left in the buffer.
        free: usize,
    },
    /// The record is longer than the header can express.
    TooLong(usize),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Full { needed, free } => write!(f, "record buffer full: need {needed} words, {free} free"),
            WriteError::TooLong(n) => write!(f, "record of {n} words is longer than {MAX_RECORD_WORDS}"),
        }
    }
}

/// Appends records to a caller-supplied word buffer. It never allocates.
pub struct RecordWriter<'a> {
    buf: &'a mut [u64],
    len: usize,
}

impl<'a> RecordWriter<'a> {
    /// A writer that starts at the front of `buf`.
    pub fn new(buf: &'a mut [u64]) -> Self {
        RecordWriter { buf, len: 0 }
    }

    /// Words written so far.
    pub fn len(&self) -> usize {
        self.len
    }

    /// True when nothing has been written.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Words still free.
    pub fn free(&self) -> usize {
        self.buf.len() - self.len
    }

    /// The words written so far. This is what [`RecordReader`] takes.
    pub fn as_words(&self) -> &[u64] {
        &self.buf[..self.len]
    }

    /// Forgets everything written.
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// Appends one record: header plus `args`.
    pub fn push(&mut self, opcode: Opcode, object: ObjectId, args: &[u64]) -> Result<(), WriteError> {
        let total = 1 + args.len();
        if total > MAX_RECORD_WORDS {
            return Err(WriteError::TooLong(total));
        }
        if total > self.free() {
            return Err(WriteError::Full { needed: total, free: self.free() });
        }
        let header = RecordHeader { opcode: opcode as u16, words: total as u16, object };
        self.buf[self.len] = header.to_word();
        self.buf[self.len + 1..self.len + total].copy_from_slice(args);
        self.len += total;
        Ok(())
    }

    /// Appends a typed call, encoding straight into the buffer (see [`crate::calls`]).
    pub fn push_call<'c, C: Call<'c>>(&mut self, object: ObjectId, call: &C) -> Result<(), WriteError> {
        if self.free() < 1 {
            return Err(WriteError::Full { needed: 1, free: self.free() });
        }
        let start = self.len;
        let n = {
            let mut w = ArgWriter::new(&mut self.buf[start + 1..]);
            call.encode(&mut w)?;
            w.finish()
        };
        let total = 1 + n;
        if total > MAX_RECORD_WORDS {
            return Err(WriteError::TooLong(total));
        }
        let header = RecordHeader { opcode: C::OPCODE as u16, words: total as u16, object };
        self.buf[start] = header.to_word();
        self.len += total;
        Ok(())
    }
}

/// One record read from a buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record<'a> {
    /// The header as stored.
    pub header: RecordHeader,
    /// The decoded opcode.
    pub opcode: Opcode,
    /// The argument words (everything after the header).
    pub args: &'a [u64],
}

impl Record<'_> {
    /// The object the call is made on.
    pub fn object(&self) -> ObjectId {
        self.header.object
    }
}

/// Why a record could not be read. `at` is the word index of the record's header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The opcode value is not in [`Opcode`].
    UnknownOpcode {
        /// Word index of the header.
        at: usize,
        /// The raw opcode value.
        raw: u16,
    },
    /// The header says the record has zero words.
    ZeroLength {
        /// Word index of the header.
        at: usize,
    },
    /// The header says the record is longer than what is left of the buffer.
    Truncated {
        /// Word index of the header.
        at: usize,
        /// The length the header claims.
        words: usize,
        /// Words left from `at`.
        available: usize,
    },
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::UnknownOpcode { at, raw } => write!(f, "unknown opcode {raw:#06x} at word {at}"),
            ReadError::ZeroLength { at } => write!(f, "record of length 0 at word {at}"),
            ReadError::Truncated { at, words, available } => {
                write!(f, "record at word {at} claims {words} words, {available} left")
            }
        }
    }
}

/// Walks a word buffer record by record. After the first error it yields nothing more.
pub struct RecordReader<'a> {
    words: &'a [u64],
    pos: usize,
    failed: bool,
}

impl<'a> RecordReader<'a> {
    /// A reader over `words`.
    pub fn new(words: &'a [u64]) -> Self {
        RecordReader { words, pos: 0, failed: false }
    }
}

impl<'a> Iterator for RecordReader<'a> {
    type Item = Result<Record<'a>, ReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.pos >= self.words.len() {
            return None;
        }
        let at = self.pos;
        let header = RecordHeader::from_word(self.words[at]);
        let result = (|| {
            let opcode = Opcode::from_u16(header.opcode).ok_or(ReadError::UnknownOpcode { at, raw: header.opcode })?;
            let n = header.words as usize;
            if n == 0 {
                return Err(ReadError::ZeroLength { at });
            }
            let available = self.words.len() - at;
            if n > available {
                return Err(ReadError::Truncated { at, words: n, available });
            }
            Ok((opcode, n))
        })();
        match result {
            Ok((opcode, n)) => {
                self.pos += n;
                Some(Ok(Record { header, opcode, args: &self.words[at + 1..at + n] }))
            }
            Err(e) => {
                self.failed = true;
                Some(Err(e))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::{DrawInstanced, SetPipelineState};
    use crate::object::ObjectKind;
    use core::mem::{align_of, size_of};
    use std::vec::Vec;

    fn list(i: u32) -> ObjectId {
        ObjectId::new(ObjectKind::List, i).unwrap()
    }

    #[test]
    fn header_layout() {
        assert_eq!(size_of::<RecordHeader>(), 8);
        assert_eq!(align_of::<RecordHeader>(), 4);
        assert_eq!(core::mem::offset_of!(RecordHeader, opcode), 0);
        assert_eq!(core::mem::offset_of!(RecordHeader, words), 2);
        assert_eq!(core::mem::offset_of!(RecordHeader, object), 4);
        let h = RecordHeader { opcode: 0x1234, words: 7, object: ObjectId(0xdead_beef) };
        assert_eq!(RecordHeader::from_word(h.to_word()), h);
    }

    #[test]
    fn header_word_matches_memory_on_little_endian() {
        let h = RecordHeader { opcode: 0x0060, words: 3, object: ObjectId(0x0300_0001) };
        // SAFETY: RecordHeader is repr(C), 8 bytes, with no padding, so all bytes are initialised.
        let raw: u64 = unsafe { core::mem::transmute::<RecordHeader, u64>(h) };
        if cfg!(target_endian = "little") {
            assert_eq!(raw, h.to_word());
        }
    }

    #[test]
    fn opcode_table() {
        assert_eq!(Opcode::ALL.len(), 61 + 6 + 9 + 14 + 2 + 2);
        for (i, &op) in Opcode::ALL.iter().enumerate() {
            assert!((op as u16 as usize) < RAW_OPCODE_LIMIT);
            assert_eq!(Opcode::from_u16(op as u16), Some(op));
            assert_eq!(op.dense_index(), i);
        }
        assert_eq!(Opcode::from_u16(0), None);
        assert_eq!(Opcode::DrawInstanced.name(), "DrawInstanced");
        assert!(Opcode::DrawInstanced.is_list_call());
        assert!(!Opcode::Execute.is_list_call());
        assert!(Opcode::Present.is_present() && Opcode::PresentPlanes.is_present());
        assert!(!Opcode::Execute.is_present());
    }

    #[test]
    fn round_trip_several_records() {
        let mut buf = [0u64; 64];
        let mut w = RecordWriter::new(&mut buf);
        w.push(Opcode::Close, list(1), &[]).unwrap();
        w.push(Opcode::Dispatch, list(1), &[8, 8, 1]).unwrap();
        w.push(Opcode::Execute, ObjectId::new(ObjectKind::Queue, 0).unwrap(), &[1, 2, 3]).unwrap();
        w.push_call(list(2), &DrawInstanced { vertex_count_per_instance: 3, instance_count: 1, start_vertex: 0, start_instance: 0 }).unwrap();
        w.push_call(list(2), &SetPipelineState { pipeline: ObjectId::new(ObjectKind::Pipeline, 9).unwrap() }).unwrap();
        assert_eq!(w.len(), 1 + 4 + 4 + 3 + 2);
        let got: Vec<_> = RecordReader::new(w.as_words()).collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(got.len(), 5);
        assert_eq!(got[0].opcode, Opcode::Close);
        assert!(got[0].args.is_empty());
        assert_eq!(got[1].args, &[8, 8, 1]);
        assert_eq!(got[2].opcode, Opcode::Execute);
        assert_eq!(got[2].object().kind(), Some(ObjectKind::Queue));
        assert_eq!(got[2].args, &[1, 2, 3]);
        assert_eq!(got[3].opcode, Opcode::DrawInstanced);
        assert_eq!(got[3].object(), list(2));
        assert_eq!(got[4].opcode, Opcode::SetPipelineState);
        assert_eq!(got[4].header.words, 2);
    }

    #[test]
    fn writer_limits() {
        let mut buf = [0u64; 3];
        let mut w = RecordWriter::new(&mut buf);
        w.push(Opcode::Dispatch, list(0), &[1, 2]).unwrap();
        assert_eq!(w.push(Opcode::Dispatch, list(0), &[1]), Err(WriteError::Full { needed: 2, free: 0 }));
        w.clear();
        assert!(w.is_empty());
        assert_eq!(w.free(), 3);
    }

    #[test]
    fn reader_reports_damage() {
        let h = |op: u16, words: u16| RecordHeader { opcode: op, words, object: ObjectId(0) }.to_word();
        let words = [h(0x0010, 1), h(0xffff, 1)];
        let mut r = RecordReader::new(&words);
        assert!(r.next().unwrap().is_ok());
        assert_eq!(r.next().unwrap(), Err(ReadError::UnknownOpcode { at: 1, raw: 0xffff }));
        assert!(r.next().is_none());
        let words = [h(0x0010, 0)];
        assert_eq!(RecordReader::new(&words).next().unwrap(), Err(ReadError::ZeroLength { at: 0 }));
        let words = [h(0x0010, 5), 0];
        assert_eq!(
            RecordReader::new(&words).next().unwrap(),
            Err(ReadError::Truncated { at: 0, words: 5, available: 2 })
        );
    }
}
