//! Reading a trace file (feature `std`).
//!
//! [`Reader`] walks the chunks of a file in order. It checks the file header, every chunk header's
//! checksum and magic, the sequence numbers, and the checksum of every payload, and it names the byte
//! offset of whatever is wrong. It does not decode payloads; [`crate::scan`] does.

use crate::chunk::{CHUNK_HEADER_BYTES, CHUNK_OPTIONAL, ChunkHeader, ChunkHeaderError, ChunkKind};
use crate::crc::crc32c;
use crate::record::ReadError;
use crate::trace::{HeaderError, TRACE_HEADER_BYTES, TraceHeader};
use std::fmt;
use std::io::{self, Read};
use std::string::String;
use std::vec::Vec;

/// A problem found in a trace, with the byte offset in the file where it starts.
#[derive(Debug)]
pub struct TraceError {
    /// File offset of the damaged structure (a chunk header, a record inside a chunk, ...).
    pub offset: u64,
    /// What is wrong.
    pub kind: ErrorKind,
}

/// What is wrong with a trace.
#[derive(Debug)]
pub enum ErrorKind {
    /// The operating system refused a read.
    Io(io::Error),
    /// The file header is not readable.
    Header(HeaderError),
    /// A chunk header is not readable.
    ChunkHeader(ChunkHeaderError),
    /// The payload does not match its checksum.
    PayloadChecksum {
        /// Stored.
        stored: u32,
        /// Computed.
        computed: u32,
    },
    /// The file ends inside a chunk.
    Truncated {
        /// Bytes the chunk needed.
        wanted: u64,
        /// Bytes there were.
        got: u64,
    },
    /// A chunk has the wrong sequence number.
    BadSequence {
        /// Expected.
        expected: u32,
        /// Found.
        got: u32,
    },
    /// A chunk of a kind this build does not know that is not marked optional.
    UnknownChunkKind(u16),
    /// A payload is stored with a codec this build cannot decode.
    UnsupportedCodec(u8),
    /// A word-level problem in a Records chunk.
    Record(ReadError),
    /// Anything else, in words.
    Other(String),
}

impl fmt::Display for TraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "at byte {}: ", self.offset)?;
        match &self.kind {
            ErrorKind::Io(e) => write!(f, "{e}"),
            ErrorKind::Header(e) => write!(f, "{e}"),
            ErrorKind::ChunkHeader(e) => write!(f, "{e}"),
            ErrorKind::PayloadChecksum { stored, computed } => {
                write!(f, "chunk payload checksum is {stored:#010x}, the bytes give {computed:#010x}")
            }
            ErrorKind::Truncated { wanted, got } => write!(f, "the file ends inside a chunk ({got} of {wanted} bytes)"),
            ErrorKind::BadSequence { expected, got } => write!(f, "chunk number {got} where {expected} was expected"),
            ErrorKind::UnknownChunkKind(k) => write!(f, "chunk kind {k} is unknown and not optional: a newer reader is needed"),
            ErrorKind::UnsupportedCodec(c) => write!(f, "chunk stored with codec {c}, which this build cannot decode"),
            ErrorKind::Record(e) => write!(f, "{e}"),
            ErrorKind::Other(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for TraceError {}

impl TraceError {
    /// An error with a message.
    pub fn other(offset: u64, msg: impl Into<String>) -> Self {
        TraceError { offset, kind: ErrorKind::Other(msg.into()) }
    }
}

/// A chunk just read: where it is and its header. The payload is in the buffer passed to
/// [`Reader::next`].
#[derive(Clone, Copy, Debug)]
pub struct ChunkInfo {
    /// File offset of the chunk header.
    pub offset: u64,
    /// The header.
    pub header: ChunkHeader,
}

impl ChunkInfo {
    /// The kind, if this build knows it.
    pub fn kind(&self) -> Option<ChunkKind> {
        ChunkKind::from_u16(self.header.kind)
    }

    /// File offset of the payload.
    pub fn payload_offset(&self) -> u64 {
        self.offset + CHUNK_HEADER_BYTES as u64
    }
}

/// The largest payload the reader will allocate for; a header claiming more is damage.
pub const MAX_PAYLOAD_BYTES: u64 = 1 << 32;

/// Reads the chunks of a trace.
pub struct Reader<R: Read> {
    r: R,
    header: TraceHeader,
    pos: u64,
    next_seq: u32,
    failed: bool,
}

impl<R: Read> Reader<R> {
    /// Reads and checks the file header.
    pub fn new(mut r: R) -> Result<Self, TraceError> {
        let mut b = [0u8; TRACE_HEADER_BYTES];
        let got = read_full(&mut r, &mut b).map_err(|e| TraceError { offset: 0, kind: ErrorKind::Io(e) })?;
        let header = TraceHeader::decode(&b[..got]).map_err(|e| TraceError { offset: 0, kind: ErrorKind::Header(e) })?;
        // A newer writer may have a longer header; its extra bytes are not ours.
        let extra = u64::from(header.header_bytes) - TRACE_HEADER_BYTES as u64;
        if extra > 0 {
            let n = io::copy(&mut (&mut r).take(extra), &mut io::sink()).map_err(|e| TraceError { offset: 96, kind: ErrorKind::Io(e) })?;
            if n < extra {
                return Err(TraceError { offset: 96 + n, kind: ErrorKind::Truncated { wanted: extra, got: n } });
            }
        }
        Ok(Reader { r, header, pos: u64::from(header.header_bytes), next_seq: 0, failed: false })
    }

    /// The file header.
    pub fn header(&self) -> &TraceHeader {
        &self.header
    }

    /// The file offset of the next chunk.
    pub fn position(&self) -> u64 {
        self.pos
    }

    /// Reads the next chunk into `payload` (replacing its contents), checking everything the framing
    /// promises. `Ok(None)` is a clean end of file, after a whole chunk. After an error the reader
    /// returns `Ok(None)`: the framing cannot be found again.
    pub fn next(&mut self, payload: &mut Vec<u8>) -> Result<Option<ChunkInfo>, TraceError> {
        if self.failed {
            return Ok(None);
        }
        let offset = self.pos;
        let res = self.read_chunk(offset, payload);
        if !matches!(res, Ok(Some(_))) {
            self.failed = true;
        }
        res
    }

    fn read_chunk(&mut self, offset: u64, payload: &mut Vec<u8>) -> Result<Option<ChunkInfo>, TraceError> {
        let err = |kind| TraceError { offset, kind };
        let mut hb = [0u8; CHUNK_HEADER_BYTES];
        let got = read_full(&mut self.r, &mut hb).map_err(|e| err(ErrorKind::Io(e)))?;
        if got == 0 {
            return Ok(None);
        }
        if got < CHUNK_HEADER_BYTES {
            return Err(err(ErrorKind::Truncated { wanted: CHUNK_HEADER_BYTES as u64, got: got as u64 }));
        }
        let header = ChunkHeader::decode(&hb).map_err(|e| err(ErrorKind::ChunkHeader(e)))?;
        if header.seq != self.next_seq {
            return Err(err(ErrorKind::BadSequence { expected: self.next_seq, got: header.seq }));
        }
        if ChunkKind::from_u16(header.kind).is_none() && header.flags & CHUNK_OPTIONAL == 0 {
            return Err(err(ErrorKind::UnknownChunkKind(header.kind)));
        }
        if header.stored_len > MAX_PAYLOAD_BYTES {
            return Err(err(ErrorKind::Other(std::format!("chunk claims {} payload bytes", header.stored_len))));
        }
        payload.clear();
        let n = (&mut self.r)
            .take(header.stored_len)
            .read_to_end(payload)
            .map_err(|e| err(ErrorKind::Io(e)))? as u64;
        if n < header.stored_len {
            return Err(err(ErrorKind::Truncated { wanted: header.total_bytes(), got: CHUNK_HEADER_BYTES as u64 + n }));
        }
        let mut pad = [0u8; 8];
        let pad_n = header.padding();
        let got = read_full(&mut self.r, &mut pad[..pad_n]).map_err(|e| err(ErrorKind::Io(e)))?;
        if got < pad_n {
            return Err(err(ErrorKind::Truncated { wanted: header.total_bytes(), got: CHUNK_HEADER_BYTES as u64 + n + got as u64 }));
        }
        let computed = crc32c(payload);
        if computed != header.payload_crc {
            return Err(err(ErrorKind::PayloadChecksum { stored: header.payload_crc, computed }));
        }
        self.pos += header.total_bytes();
        self.next_seq += 1;
        Ok(Some(ChunkInfo { offset, header }))
    }
}

/// Reads until `buf` is full or the stream ends; returns how many bytes it got.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// The words of a Records payload, or `None` when its length is not a multiple of 8.
pub fn payload_words(payload: &[u8]) -> Option<Vec<u64>> {
    if !payload.len().is_multiple_of(8) {
        return None;
    }
    Some(payload.as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect())
}

/// A [`crate::writer::Sink`] over anything that can write and seek, such as a file.
pub struct IoSink<W: io::Write + io::Seek>(pub W);

impl<W: io::Write + io::Seek> crate::writer::Sink for IoSink<W> {
    type Error = io::Error;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), io::Error> {
        self.0.write_all(bytes)
    }

    fn patch(&mut self, offset: u64, bytes: &[u8]) -> Result<bool, io::Error> {
        self.0.seek(io::SeekFrom::Start(offset))?;
        self.0.write_all(bytes)?;
        self.0.seek(io::SeekFrom::End(0))?;
        Ok(true)
    }
}

/// A sink that collects the bytes in memory.
#[derive(Default)]
pub struct VecSink(pub Vec<u8>);

impl crate::writer::Sink for VecSink {
    type Error = core::convert::Infallible;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn patch(&mut self, offset: u64, bytes: &[u8]) -> Result<bool, Self::Error> {
        let o = offset as usize;
        self.0[o..o + bytes.len()].copy_from_slice(bytes);
        Ok(true)
    }
}
