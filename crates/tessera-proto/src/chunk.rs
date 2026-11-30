//! Chunk framing (`docs/trace-format.md`, section 3).
//!
//! After the file header a trace is a sequence of chunks. Each starts on a multiple of 8 bytes with a
//! 40-byte header, then the payload, then zero padding up to the next multiple of 8. The padding is not
//! counted in `stored_len`.

use crate::crc::{Crc32c, crc32c};

/// The first four bytes of every chunk header: `TCHK`.
pub const CHUNK_MAGIC: u32 = u32::from_le_bytes(*b"TCHK");

/// The size of a chunk header in bytes.
pub const CHUNK_HEADER_BYTES: usize = 40;

/// Chunk flag: a reader that does not know this chunk's kind may skip it. Without the flag an
/// unknown kind makes the file unreadable for that reader.
pub const CHUNK_OPTIONAL: u8 = 1;

/// What a chunk holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum ChunkKind {
    /// Capture information ([`CaptureInfo`]). The first chunk.
    Info = 1,
    /// Call records. Tag 0: the timeline; tag `n > 0`: recording `n` of a list.
    Records = 2,
    /// Shader containers, each once, by hash ([`ShaderEntryHeader`]).
    Shaders = 3,
    /// Page data ([`crate::memory::PageEntryHeader`]); the tag is the epoch.
    Pages = 4,
    /// The directory and the totals ([`Totals`], [`IndexEntry`]). The last chunk.
    Index = 5,
    /// Bytes the renderer itself stored into title memory (read-back landings of the live tee); the tag is the epoch
    /// staged last before them. Written with [`CHUNK_OPTIONAL`]; informational, a replay applies nothing from it
    /// ([`RendererWrites`]).
    RendererWrites = 6,
}

impl ChunkKind {
    /// Every kind.
    pub const ALL: [ChunkKind; 6] = [ChunkKind::Info, ChunkKind::Records, ChunkKind::Shaders, ChunkKind::Pages, ChunkKind::Index, ChunkKind::RendererWrites];

    /// The kind with raw value `v`.
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            1 => Some(ChunkKind::Info),
            2 => Some(ChunkKind::Records),
            3 => Some(ChunkKind::Shaders),
            4 => Some(ChunkKind::Pages),
            5 => Some(ChunkKind::Index),
            6 => Some(ChunkKind::RendererWrites),
            _ => None,
        }
    }

    /// A short name.
    pub const fn name(self) -> &'static str {
        match self {
            ChunkKind::Info => "info",
            ChunkKind::Records => "records",
            ChunkKind::Shaders => "shaders",
            ChunkKind::Pages => "pages",
            ChunkKind::Index => "index",
            ChunkKind::RendererWrites => "renderer-writes",
        }
    }
}

/// How a payload is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    /// As is: `stored_len == raw_len`.
    None = 0,
    /// Zstandard, one frame. Reserved: this build writes none and reads none (see the specification).
    Zstd = 1,
}

impl Codec {
    /// The codec with raw value `v`.
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Codec::None),
            1 => Some(Codec::Zstd),
            _ => None,
        }
    }
}

/// A chunk header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkHeader {
    /// A [`ChunkKind`] value (may be one this build does not know).
    pub kind: u16,
    /// A [`Codec`] value.
    pub codec: u8,
    /// `CHUNK_*` flags.
    pub flags: u8,
    /// 0 for the first chunk, then one more each.
    pub seq: u32,
    /// Kind-specific: the recording id of a Records chunk (0 for the timeline), the epoch of a Pages
    /// chunk.
    pub tag: u32,
    /// Payload bytes on disk.
    pub stored_len: u64,
    /// Payload bytes once decoded.
    pub raw_len: u64,
    /// CRC-32C of the stored payload.
    pub payload_crc: u32,
}

/// Why a chunk header could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkHeaderError {
    /// Fewer than 40 bytes.
    Short(usize),
    /// The magic is not [`CHUNK_MAGIC`].
    BadMagic(u32),
    /// The header checksum does not match.
    BadChecksum {
        /// Stored.
        stored: u32,
        /// Computed.
        computed: u32,
    },
}

impl core::fmt::Display for ChunkHeaderError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ChunkHeaderError::Short(n) => write!(f, "chunk header cut short after {n} bytes"),
            ChunkHeaderError::BadMagic(m) => write!(f, "chunk magic is {m:#010x}, not TCHK"),
            ChunkHeaderError::BadChecksum { stored, computed } => {
                write!(f, "chunk header checksum is {stored:#010x}, the bytes give {computed:#010x}")
            }
        }
    }
}

impl ChunkHeader {
    /// The encoded header.
    pub fn encode(&self) -> [u8; CHUNK_HEADER_BYTES] {
        let mut b = [0u8; CHUNK_HEADER_BYTES];
        b[0..4].copy_from_slice(&CHUNK_MAGIC.to_le_bytes());
        b[4..6].copy_from_slice(&self.kind.to_le_bytes());
        b[6] = self.codec;
        b[7] = self.flags;
        b[8..12].copy_from_slice(&self.seq.to_le_bytes());
        b[12..16].copy_from_slice(&self.tag.to_le_bytes());
        b[16..24].copy_from_slice(&self.stored_len.to_le_bytes());
        b[24..32].copy_from_slice(&self.raw_len.to_le_bytes());
        b[32..36].copy_from_slice(&self.payload_crc.to_le_bytes());
        let crc = crc32c(&b[..36]);
        b[36..40].copy_from_slice(&crc.to_le_bytes());
        b
    }

    /// Reads a header from the front of `b`.
    pub fn decode(b: &[u8]) -> Result<Self, ChunkHeaderError> {
        if b.len() < CHUNK_HEADER_BYTES {
            return Err(ChunkHeaderError::Short(b.len()));
        }
        let u32_at = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let u64_at = |at: usize| {
            let mut x = [0u8; 8];
            x.copy_from_slice(&b[at..at + 8]);
            u64::from_le_bytes(x)
        };
        let magic = u32_at(0);
        if magic != CHUNK_MAGIC {
            return Err(ChunkHeaderError::BadMagic(magic));
        }
        let stored = u32_at(36);
        let computed = crc32c(&b[..36]);
        if stored != computed {
            return Err(ChunkHeaderError::BadChecksum { stored, computed });
        }
        Ok(ChunkHeader {
            kind: u16::from_le_bytes([b[4], b[5]]),
            codec: b[6],
            flags: b[7],
            seq: u32_at(8),
            tag: u32_at(12),
            stored_len: u64_at(16),
            raw_len: u64_at(24),
            payload_crc: u32_at(32),
        })
    }

    /// Bytes of padding after the payload.
    pub const fn padding(&self) -> usize {
        (8 - (self.stored_len % 8) as usize) % 8
    }

    /// Bytes the chunk takes in the file.
    pub const fn total_bytes(&self) -> u64 {
        CHUNK_HEADER_BYTES as u64 + self.stored_len + self.padding() as u64
    }
}

/// The CRC-32C of payload parts as if they were one slice.
pub fn payload_crc(parts: &[&[u8]]) -> u32 {
    let mut c = Crc32c::new();
    for p in parts {
        c.update(p);
    }
    c.finish()
}

/// The payload of the Info chunk: facts about the capture. 64 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureInfo {
    /// The recorder's own version number.
    pub recorder_version: u32,
    /// Address bits of the title's memory (VIctory keeps title memory below 2^40).
    pub address_bits: u32,
    /// BLAKE3 of the title executable, or zeros. A hash only; no game bytes.
    pub title_hash: [u8; 32],
    /// Frames asked for.
    pub frames_requested: u32,
    /// Bit 0: the title was stopped while the snapshot was taken.
    pub flags: u32,
    /// Reserved, zero.
    pub reserved: [u64; 2],
}

impl CaptureInfo {
    /// Bytes of the payload.
    pub const BYTES: usize = 64;

    /// The encoded payload.
    pub fn encode(&self) -> [u8; 64] {
        let mut b = [0u8; 64];
        b[0..4].copy_from_slice(&self.recorder_version.to_le_bytes());
        b[4..8].copy_from_slice(&self.address_bits.to_le_bytes());
        b[8..40].copy_from_slice(&self.title_hash);
        b[40..44].copy_from_slice(&self.frames_requested.to_le_bytes());
        b[44..48].copy_from_slice(&self.flags.to_le_bytes());
        b[48..56].copy_from_slice(&self.reserved[0].to_le_bytes());
        b[56..64].copy_from_slice(&self.reserved[1].to_le_bytes());
        b
    }

    /// Reads the payload; extra bytes after the first 64 are ignored (a newer writer's).
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..64)?;
        let u32_at = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let u64_at = |at: usize| {
            let mut x = [0u8; 8];
            x.copy_from_slice(&b[at..at + 8]);
            u64::from_le_bytes(x)
        };
        let mut title_hash = [0u8; 32];
        title_hash.copy_from_slice(&b[8..40]);
        Some(CaptureInfo {
            recorder_version: u32_at(0),
            address_bits: u32_at(4),
            title_hash,
            frames_requested: u32_at(40),
            flags: u32_at(44),
            reserved: [u64_at(48), u64_at(56)],
        })
    }
}

/// The header of one entry of a Shaders chunk (40 bytes): the BLAKE3 of the container, its stage and
/// its length. The container's bytes follow, padded with zero to a multiple of 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaderEntryHeader {
    /// BLAKE3 of the container.
    pub hash: [u8; 32],
    /// The stage as a [`crate::create::subobject`] kind, 0 when unknown.
    pub stage: u32,
    /// Bytes of the container.
    pub len: u32,
}

impl ShaderEntryHeader {
    /// Bytes of an encoded header.
    pub const BYTES: usize = 40;

    /// Zero bytes after the container to reach a multiple of 8.
    pub const fn padding(&self) -> usize {
        (8 - (self.len as usize % 8)) % 8
    }

    /// The encoded header.
    pub fn encode(&self) -> [u8; 40] {
        let mut b = [0u8; 40];
        b[..32].copy_from_slice(&self.hash);
        b[32..36].copy_from_slice(&self.stage.to_le_bytes());
        b[36..40].copy_from_slice(&self.len.to_le_bytes());
        b
    }

    /// Reads a header from the front of `b`.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..40)?;
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&b[..32]);
        Some(ShaderEntryHeader {
            hash,
            stage: u32::from_le_bytes([b[32], b[33], b[34], b[35]]),
            len: u32::from_le_bytes([b[36], b[37], b[38], b[39]]),
        })
    }
}

/// One entry of a Shaders chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaderEntry<'a> {
    /// The header.
    pub header: ShaderEntryHeader,
    /// The container's bytes.
    pub bytes: &'a [u8],
}

/// Walks the entries of a Shaders payload. After the first error it yields nothing more; the error is
/// the payload offset of the damaged entry.
pub struct ShaderEntries<'a> {
    payload: &'a [u8],
    at: usize,
    failed: bool,
}

impl<'a> ShaderEntries<'a> {
    /// A walker over `payload`.
    pub fn new(payload: &'a [u8]) -> Self {
        ShaderEntries { payload, at: 0, failed: false }
    }
}

impl<'a> Iterator for ShaderEntries<'a> {
    type Item = Result<ShaderEntry<'a>, usize>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.at >= self.payload.len() {
            return None;
        }
        let at = self.at;
        let res = (|| {
            let header = ShaderEntryHeader::decode(&self.payload[at..])?;
            let start = at + ShaderEntryHeader::BYTES;
            let end = start.checked_add(header.len as usize)?;
            let bytes = self.payload.get(start..end)?;
            let next = end + header.padding();
            (next <= self.payload.len()).then_some((ShaderEntry { header, bytes }, next))
        })();
        match res {
            Some((e, next)) => {
                self.at = next;
                Some(Ok(e))
            }
            None => {
                self.failed = true;
                Some(Err(at))
            }
        }
    }
}

/// One line of the directory in the Index chunk (24 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    /// The chunk's kind.
    pub kind: u16,
    /// The chunk's codec.
    pub codec: u8,
    /// The chunk's flags.
    pub flags: u8,
    /// The chunk's tag.
    pub tag: u32,
    /// The file offset of the chunk header.
    pub offset: u64,
    /// The chunk's stored length.
    pub stored_len: u64,
}

impl IndexEntry {
    /// Bytes of an encoded entry.
    pub const BYTES: usize = 24;

    /// The encoded entry.
    pub fn encode(&self) -> [u8; 24] {
        let mut b = [0u8; 24];
        b[0..2].copy_from_slice(&self.kind.to_le_bytes());
        b[2] = self.codec;
        b[3] = self.flags;
        b[4..8].copy_from_slice(&self.tag.to_le_bytes());
        b[8..16].copy_from_slice(&self.offset.to_le_bytes());
        b[16..24].copy_from_slice(&self.stored_len.to_le_bytes());
        b
    }

    /// Reads an entry from the front of `b`.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..24)?;
        let mut o = [0u8; 8];
        o.copy_from_slice(&b[8..16]);
        let mut l = [0u8; 8];
        l.copy_from_slice(&b[16..24]);
        Some(IndexEntry {
            kind: u16::from_le_bytes([b[0], b[1]]),
            codec: b[2],
            flags: b[3],
            tag: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            offset: u64::from_le_bytes(o),
            stored_len: u64::from_le_bytes(l),
        })
    }
}

/// What the recorder counted, in the Index chunk: 16 counters of 8 bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Chunks before the Index chunk.
    pub chunks: u64,
    /// Records in the timeline.
    pub timeline_records: u64,
    /// Records in list recordings.
    pub list_records: u64,
    /// List recordings.
    pub recordings: u64,
    /// Direct draws.
    pub draws: u64,
    /// Direct dispatches.
    pub dispatches: u64,
    /// Frames.
    pub frames: u64,
    /// Queue submissions.
    pub executes: u64,
    /// Objects created.
    pub objects: u64,
    /// Shader containers.
    pub shaders: u64,
    /// Bytes of shader containers.
    pub shader_bytes: u64,
    /// Pages stored in epoch 0.
    pub snapshot_pages: u64,
    /// Pages stored in later epochs.
    pub delta_pages: u64,
    /// Bytes of page data stored.
    pub page_bytes: u64,
    /// Memory records.
    pub memory_records: u64,
    /// Reserved.
    pub reserved: u64,
}

impl Totals {
    /// Bytes of the encoded totals.
    pub const BYTES: usize = 128;

    fn fields(&self) -> [u64; 16] {
        [
            self.chunks,
            self.timeline_records,
            self.list_records,
            self.recordings,
            self.draws,
            self.dispatches,
            self.frames,
            self.executes,
            self.objects,
            self.shaders,
            self.shader_bytes,
            self.snapshot_pages,
            self.delta_pages,
            self.page_bytes,
            self.memory_records,
            self.reserved,
        ]
    }

    /// The encoded totals.
    pub fn encode(&self) -> [u8; 128] {
        let mut b = [0u8; 128];
        for (c, v) in b.as_chunks_mut::<8>().0.iter_mut().zip(self.fields()) {
            c.copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    /// Reads the totals from the front of `b`.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..128)?;
        let mut v = [0u64; 16];
        for (slot, c) in v.iter_mut().zip(b.as_chunks::<8>().0) {
            *slot = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        }
        Some(Totals {
            chunks: v[0],
            timeline_records: v[1],
            list_records: v[2],
            recordings: v[3],
            draws: v[4],
            dispatches: v[5],
            frames: v[6],
            executes: v[7],
            objects: v[8],
            shaders: v[9],
            shader_bytes: v[10],
            snapshot_pages: v[11],
            delta_pages: v[12],
            page_bytes: v[13],
            memory_records: v[14],
            reserved: v[15],
        })
    }
}

/// The header of one entry of a RendererWrites chunk (16 bytes): the title address and the byte count. The bytes
/// follow, padded with zero to a multiple of 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RendererWriteHeader {
    /// Title address of the first byte.
    pub address: u64,
    /// Bytes stored.
    pub len: u64,
}

impl RendererWriteHeader {
    /// Bytes of an encoded header.
    pub const BYTES: usize = 16;

    /// Zero bytes after the data to reach a multiple of 8.
    pub const fn padding(&self) -> usize {
        ((8 - (self.len % 8)) % 8) as usize
    }

    /// The encoded header.
    pub fn encode(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&self.address.to_le_bytes());
        b[8..].copy_from_slice(&self.len.to_le_bytes());
        b
    }

    /// Reads a header from the front of `b`.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..16)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(&b[..8]);
        let mut l = [0u8; 8];
        l.copy_from_slice(&b[8..16]);
        Some(RendererWriteHeader { address: u64::from_le_bytes(a), len: u64::from_le_bytes(l) })
    }
}

/// Walks the entries of a RendererWrites payload: `(header, bytes)`, or the payload offset of the first damaged
/// entry. After an error it yields nothing more.
pub struct RendererWrites<'a> {
    payload: &'a [u8],
    at: usize,
}

impl<'a> RendererWrites<'a> {
    /// A walker over `payload`.
    pub fn new(payload: &'a [u8]) -> Self {
        RendererWrites { payload, at: 0 }
    }
}

impl<'a> Iterator for RendererWrites<'a> {
    type Item = Result<(RendererWriteHeader, &'a [u8]), usize>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.at >= self.payload.len() {
            return None;
        }
        let at = self.at;
        let fail = |w: &mut Self| {
            w.at = w.payload.len();
            Some(Err(at))
        };
        let Some(h) = RendererWriteHeader::decode(&self.payload[at..]) else { return fail(self) };
        let start = at + RendererWriteHeader::BYTES;
        let Some(end) = usize::try_from(h.len).ok().and_then(|n| start.checked_add(n)) else { return fail(self) };
        let Some(data) = self.payload.get(start..end) else { return fail(self) };
        self.at = end + h.padding();
        Some(Ok((h, data)))
    }
}

/// Bytes of an Index payload with `n` entries.
pub const fn index_payload_bytes(n: usize) -> usize {
    Totals::BYTES + n * IndexEntry::BYTES
}

/// Writes an Index payload (the totals, then the entries) into `out`, which must be exactly
/// [`index_payload_bytes`]`(entries.len())` long. Returns `false` when it is not.
pub fn encode_index(totals: &Totals, entries: &[IndexEntry], out: &mut [u8]) -> bool {
    if out.len() != index_payload_bytes(entries.len()) {
        return false;
    }
    out[..Totals::BYTES].copy_from_slice(&totals.encode());
    for (slot, e) in out[Totals::BYTES..].as_chunks_mut::<{ IndexEntry::BYTES }>().0.iter_mut().zip(entries) {
        slot.copy_from_slice(&e.encode());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::size_of;

    #[test]
    fn chunk_header_round_trip_and_damage() {
        let h = ChunkHeader { kind: 2, codec: 0, flags: 0, seq: 9, tag: 3, stored_len: 13, raw_len: 13, payload_crc: 0xdead_beef };
        let b = h.encode();
        assert_eq!(b.len(), CHUNK_HEADER_BYTES);
        assert_eq!(ChunkHeader::decode(&b), Ok(h));
        assert_eq!(h.padding(), 3);
        assert_eq!(h.total_bytes(), 40 + 13 + 3);
        let mut bad = b;
        bad[17] ^= 4;
        assert!(matches!(ChunkHeader::decode(&bad), Err(ChunkHeaderError::BadChecksum { .. })));
        let mut bad = b;
        bad[0] = 0;
        assert!(matches!(ChunkHeader::decode(&bad), Err(ChunkHeaderError::BadMagic(_))));
        assert_eq!(ChunkHeader::decode(&b[..39]), Err(ChunkHeaderError::Short(39)));
    }

    #[test]
    fn kinds_and_codecs() {
        for k in ChunkKind::ALL {
            assert_eq!(ChunkKind::from_u16(k as u16), Some(k));
        }
        assert_eq!(ChunkKind::from_u16(99), None);
        assert_eq!(Codec::from_u8(1), Some(Codec::Zstd));
        assert_eq!(Codec::from_u8(2), None);
    }

    #[test]
    fn payload_structs() {
        let i = CaptureInfo { recorder_version: 1, address_bits: 40, title_hash: [3; 32], frames_requested: 3, flags: 1, reserved: [0; 2] };
        assert_eq!(CaptureInfo::decode(&i.encode()), Some(i));
        let s = ShaderEntryHeader { hash: [9; 32], stage: 2, len: 13 };
        assert_eq!(ShaderEntryHeader::decode(&s.encode()), Some(s));
        assert_eq!(s.padding(), 3);
        let e = IndexEntry { kind: 4, codec: 0, flags: 1, tag: 2, offset: 1 << 40, stored_len: 77 };
        assert_eq!(IndexEntry::decode(&e.encode()), Some(e));
        let t = Totals { chunks: 5, draws: 6, page_bytes: 1 << 33, ..Totals::default() };
        assert_eq!(Totals::decode(&t.encode()), Some(t));
        assert_eq!(size_of::<Totals>(), Totals::BYTES);
        let mut out = [0u8; index_payload_bytes(2)];
        assert!(encode_index(&t, &[e, e], &mut out));
        assert!(!encode_index(&t, &[e], &mut out));
    }

    #[test]
    fn shader_entries_walk() {
        let mut p = std::vec::Vec::new();
        for (n, byte) in [(13u32, 1u8), (16, 2)] {
            let h = ShaderEntryHeader { hash: [byte; 32], stage: 1, len: n };
            p.extend_from_slice(&h.encode());
            p.extend(core::iter::repeat_n(byte, n as usize));
            p.extend(core::iter::repeat_n(0u8, h.padding()));
        }
        let got: std::vec::Vec<_> = ShaderEntries::new(&p).collect::<Result<_, _>>().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].bytes.len(), 13);
        assert!(ShaderEntries::new(&p[..p.len() - 9]).any(|e| e.is_err()));
    }

    #[test]
    fn renderer_write_entries_round_trip_and_stop_at_damage() {
        let mut p = std::vec::Vec::new();
        for (a, bytes) in [(0x1000u64, &b"abc"[..]), (0x2_0000, &b"12345678"[..])] {
            let h = RendererWriteHeader { address: a, len: bytes.len() as u64 };
            p.extend_from_slice(&h.encode());
            p.extend_from_slice(bytes);
            p.extend(core::iter::repeat_n(0u8, h.padding()));
        }
        assert_eq!(p.len() % 8, 0);
        let got: std::vec::Vec<_> = RendererWrites::new(&p).map(|e| e.unwrap()).map(|(h, d)| (h.address, d.to_vec())).collect();
        assert_eq!(got, std::vec![(0x1000, b"abc".to_vec()), (0x2_0000, b"12345678".to_vec())]);
        let cut = &p[..p.len() - 4];
        let r: std::vec::Vec<_> = RendererWrites::new(cut).collect();
        assert_eq!(r.len(), 2);
        assert_eq!(r[1], Err(24));
    }
}
