//! The trace writer: `no_std`, no allocation, appends to a caller-supplied [`Sink`].
//!
//! The recorder runs inside a Windows process and implements [`Sink`] over a file handle. The writer
//! keeps no buffer of its own: a chunk is written as a 40-byte header, the caller's payload parts and
//! at most 7 bytes of padding, so a payload is never copied. The checksum is taken over the parts
//! before the first byte is written.
//!
//! Chunks are written whole and in sequence. A recording cut short by a crash is a valid prefix: the
//! reader stops at the first damaged or missing chunk and reports it.

use crate::chunk::{CHUNK_HEADER_BYTES, ChunkHeader, ChunkKind, Codec, IndexEntry, index_payload_bytes, payload_crc};
use crate::trace::{FLAG_FINISHED, TRACE_HEADER_BYTES, TraceHeader};

/// Where trace bytes go.
pub trait Sink {
    /// What a failed write reports.
    type Error: core::fmt::Debug;

    /// Appends `bytes`.
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;

    /// Overwrites bytes already written, at file offset `offset`. Returns `Ok(false)` when the sink
    /// cannot (a pipe): the writer then leaves the header's counters at zero.
    fn patch(&mut self, offset: u64, bytes: &[u8]) -> Result<bool, Self::Error> {
        let _ = (offset, bytes);
        Ok(false)
    }
}

/// Where a chunk went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkPos {
    /// The file offset of the chunk header.
    pub offset: u64,
    /// The header as written.
    pub header: ChunkHeader,
}

impl ChunkPos {
    /// The directory line for this chunk.
    pub fn index_entry(&self) -> IndexEntry {
        IndexEntry {
            kind: self.header.kind,
            codec: self.header.codec,
            flags: self.header.flags,
            tag: self.header.tag,
            offset: self.offset,
            stored_len: self.header.stored_len,
        }
    }
}

/// Appends a trace to a sink.
pub struct TraceWriter<S: Sink> {
    sink: S,
    header: TraceHeader,
    offset: u64,
    seq: u32,
}

const ZEROS: [u8; 8] = [0; 8];

impl<S: Sink> TraceWriter<S> {
    /// Starts a trace: writes `header` (with `header_bytes` forced to the size of this build's header).
    pub fn new(mut sink: S, mut header: TraceHeader) -> Result<Self, S::Error> {
        header.header_bytes = TRACE_HEADER_BYTES as u32;
        sink.write_all(&header.encode())?;
        Ok(TraceWriter { sink, header, offset: TRACE_HEADER_BYTES as u64, seq: 0 })
    }

    /// The file offset the next chunk will have.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Chunks written so far.
    pub fn chunks(&self) -> u32 {
        self.seq
    }

    /// The header as it will be patched at [`TraceWriter::finish`]; set `draws` and `frames` here.
    pub fn header_mut(&mut self) -> &mut TraceHeader {
        &mut self.header
    }

    /// Writes one chunk whose payload is the concatenation of `parts`, stored as is.
    pub fn write_chunk(&mut self, kind: ChunkKind, tag: u32, flags: u8, parts: &[&[u8]]) -> Result<ChunkPos, S::Error> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        self.write_stored(kind as u16, tag, flags, Codec::None as u8, len as u64, parts)
    }

    /// Writes one chunk whose payload the caller already encoded with `codec`; `raw_len` is its size
    /// once decoded. For [`Codec::None`] pass the same length for both.
    pub fn write_stored(
        &mut self,
        kind: u16,
        tag: u32,
        flags: u8,
        codec: u8,
        raw_len: u64,
        parts: &[&[u8]],
    ) -> Result<ChunkPos, S::Error> {
        let stored_len: usize = parts.iter().map(|p| p.len()).sum();
        let header = ChunkHeader {
            kind,
            codec,
            flags,
            seq: self.seq,
            tag,
            stored_len: stored_len as u64,
            raw_len,
            payload_crc: payload_crc(parts),
        };
        let pos = ChunkPos { offset: self.offset, header };
        self.sink.write_all(&header.encode())?;
        for p in parts {
            if !p.is_empty() {
                self.sink.write_all(p)?;
            }
        }
        let pad = header.padding();
        if pad > 0 {
            self.sink.write_all(&ZEROS[..pad])?;
        }
        self.offset += header.total_bytes();
        self.seq += 1;
        Ok(pos)
    }

    /// Ends the trace: writes the Index chunk from `index_payload` (build it with
    /// [`crate::chunk::encode_index`]) and patches the header with the totals. Returns the index
    /// chunk's position.
    pub fn finish(&mut self, index_payload: &[u8]) -> Result<ChunkPos, S::Error> {
        let pos = self.write_chunk(ChunkKind::Index, 0, 0, &[index_payload])?;
        self.header.flags |= FLAG_FINISHED;
        self.header.chunks = u64::from(self.seq);
        self.header.file_bytes = self.offset;
        self.header.index_offset = pos.offset;
        self.sink.patch(0, &self.header.encode())?;
        Ok(pos)
    }

    /// The sink, to flush it between chunks (a buffered file).
    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }

    /// Gives the sink back.
    pub fn into_sink(self) -> S {
        self.sink
    }
}

/// Bytes of an index chunk with `n` entries, header and padding included.
pub const fn index_chunk_bytes(n: usize) -> usize {
    CHUNK_HEADER_BYTES + index_payload_bytes(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::{Totals, encode_index};
    use std::vec::Vec;

    #[derive(Default)]
    struct VecSink {
        bytes: Vec<u8>,
        can_patch: bool,
    }

    impl Sink for VecSink {
        type Error = ();
        fn write_all(&mut self, b: &[u8]) -> Result<(), ()> {
            self.bytes.extend_from_slice(b);
            Ok(())
        }
        fn patch(&mut self, offset: u64, b: &[u8]) -> Result<bool, ()> {
            if !self.can_patch {
                return Ok(false);
            }
            self.bytes[offset as usize..offset as usize + b.len()].copy_from_slice(b);
            Ok(true)
        }
    }

    #[test]
    fn chunks_are_framed_padded_and_numbered() {
        let mut w = TraceWriter::new(VecSink { can_patch: true, ..Default::default() }, TraceHeader::new()).unwrap();
        let a = w.write_chunk(ChunkKind::Records, 0, 0, &[b"abc", b"de"]).unwrap();
        let b = w.write_chunk(ChunkKind::Pages, 1, 0, &[&[7u8; 16]]).unwrap();
        assert_eq!(a.offset, 96);
        assert_eq!(a.header.stored_len, 5);
        assert_eq!(b.offset, 96 + 40 + 8);
        assert_eq!((a.header.seq, b.header.seq), (0, 1));
        let e = [a.index_entry(), b.index_entry()];
        let mut payload = [0u8; index_payload_bytes(2)];
        assert!(encode_index(&Totals::default(), &e, &mut payload));
        w.header_mut().frames = 3;
        let idx = w.finish(&payload).unwrap();
        let bytes = w.into_sink().bytes;
        assert_eq!(bytes.len() as u64, idx.offset + idx.header.total_bytes());
        assert_eq!(bytes.len() % 8, 0);
        let h = TraceHeader::decode(&bytes).unwrap();
        assert_eq!(h.flags & FLAG_FINISHED, FLAG_FINISHED);
        assert_eq!((h.chunks, h.frames, h.file_bytes, h.index_offset), (3, 3, bytes.len() as u64, idx.offset));
        let ch = ChunkHeader::decode(&bytes[96..]).unwrap();
        assert_eq!(ch, a.header);
        assert_eq!(payload_crc(&[b"abcde"]), ch.payload_crc);
    }

    #[test]
    fn a_sink_that_cannot_patch_leaves_the_counters_zero() {
        let mut w = TraceWriter::new(VecSink::default(), TraceHeader::new()).unwrap();
        w.write_chunk(ChunkKind::Info, 0, 0, &[&[0u8; 64]]).unwrap();
        w.finish(&[0u8; Totals::BYTES]).unwrap();
        let bytes = w.into_sink().bytes;
        let h = TraceHeader::decode(&bytes).unwrap();
        assert_eq!((h.flags & FLAG_FINISHED, h.chunks, h.file_bytes), (0, 0, 0));
    }
}
