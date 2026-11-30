//! The trace file header (`docs/trace-format.md`, section 2).
//!
//! The header is the first [`TRACE_HEADER_BYTES`] bytes of a file. Everything a recorder cannot know
//! when it starts (counts, the file's length, where the index is) is zero until `finish` rewrites the
//! header, and stays zero in a recording that was cut short. A reader must treat those fields as hints
//! and take the truth from the chunks.

use crate::crc::crc32c;

/// The first 8 bytes of every trace file.
pub const TRACE_MAGIC: [u8; 8] = *b"TESSTRC\0";

/// The version of the format this build writes.
pub const TRACE_VERSION: u32 = 1;

/// The newest version this build reads. A file whose `min_reader` is higher is refused.
pub const READER_VERSION: u32 = 1;

/// The size of the encoded header in bytes.
pub const TRACE_HEADER_BYTES: usize = 96;

/// Header flag: `finish` ran, so `file_bytes` and `index_offset` are set.
pub const FLAG_FINISHED: u32 = 1;
/// Header flag: the snapshot holds every mapped page. Without it the snapshot holds only pages the
/// recorder judged referenced, and a replay must count reads of the others.
pub const FLAG_SNAPSHOT_COMPLETE: u32 = 2;

/// The header at the start of a trace file. All integers are little endian on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceHeader {
    /// The version of the writer.
    pub version: u32,
    /// The size of the header in bytes; chunks start here. At least [`TRACE_HEADER_BYTES`].
    pub header_bytes: u32,
    /// The oldest reader version that can read this file.
    pub min_reader: u32,
    /// The page size the trace was recorded with, in bytes.
    pub page_size: u32,
    /// `FLAG_*` bits. Unknown bits are ignored by readers.
    pub flags: u32,
    /// How descriptor records in heap memory are encoded (see `crate::views`).
    pub descriptor_encoding: u32,
    /// Wall clock time of the recording start, seconds since the Unix epoch, 0 when unknown.
    pub created_unix_s: u64,
    /// Direct draws in the file (0 until finished).
    pub draws: u64,
    /// Frames (presents) in the file (0 until finished).
    pub frames: u64,
    /// Chunks in the file (0 until finished).
    pub chunks: u64,
    /// The file's length in bytes (0 until finished).
    pub file_bytes: u64,
    /// Offset of the Index chunk (0 until finished).
    pub index_offset: u64,
    /// How many frames the recorder was asked for.
    pub frames_requested: u32,
}

/// Why a header could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderError {
    /// Fewer than [`TRACE_HEADER_BYTES`] bytes were given.
    TooShort(usize),
    /// The first 8 bytes are not [`TRACE_MAGIC`].
    BadMagic,
    /// The version is 0, which no build ever wrote as a trace.
    UnsupportedVersion(u32),
    /// The header declares a size below [`TRACE_HEADER_BYTES`].
    BadHeaderSize(u32),
    /// The file needs a newer reader.
    NeedsNewerReader {
        /// The `min_reader` of the file.
        needs: u32,
        /// The newest version this build reads.
        have: u32,
    },
    /// The checksum of the header does not match.
    BadChecksum {
        /// The stored checksum.
        stored: u32,
        /// The checksum of the bytes.
        computed: u32,
    },
}

impl core::fmt::Display for HeaderError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            HeaderError::TooShort(n) => write!(f, "only {n} bytes, a header is {TRACE_HEADER_BYTES}"),
            HeaderError::BadMagic => write!(f, "not a tessera trace (bad magic)"),
            HeaderError::UnsupportedVersion(v) => write!(f, "trace version {v} is not supported (this build writes {TRACE_VERSION})"),
            HeaderError::BadHeaderSize(n) => write!(f, "header size {n} is below {TRACE_HEADER_BYTES}"),
            HeaderError::NeedsNewerReader { needs, have } => {
                write!(f, "the trace needs a reader of version {needs}, this build reads up to {have}")
            }
            HeaderError::BadChecksum { stored, computed } => {
                write!(f, "header checksum is {stored:#010x}, the bytes give {computed:#010x}")
            }
        }
    }
}

impl Default for TraceHeader {
    fn default() -> Self {
        Self::new()
    }
}

impl TraceHeader {
    /// A header with this build's version and sizes and all counts zero.
    pub const fn new() -> Self {
        TraceHeader {
            version: TRACE_VERSION,
            header_bytes: TRACE_HEADER_BYTES as u32,
            min_reader: 1,
            page_size: crate::page::PAGE_SIZE as u32,
            flags: 0,
            descriptor_encoding: crate::views::ENCODING_VICTORY_V1,
            created_unix_s: 0,
            draws: 0,
            frames: 0,
            chunks: 0,
            file_bytes: 0,
            index_offset: 0,
            frames_requested: 0,
        }
    }

    /// The bytes of the header as written to a file.
    pub fn encode(&self) -> [u8; TRACE_HEADER_BYTES] {
        let mut out = [0u8; TRACE_HEADER_BYTES];
        out[..8].copy_from_slice(&TRACE_MAGIC);
        let mut at = 8;
        for v in [self.version, self.header_bytes, self.min_reader, self.page_size, self.flags, self.descriptor_encoding] {
            out[at..at + 4].copy_from_slice(&v.to_le_bytes());
            at += 4;
        }
        for v in [self.created_unix_s, self.draws, self.frames, self.chunks, self.file_bytes, self.index_offset] {
            out[at..at + 8].copy_from_slice(&v.to_le_bytes());
            at += 8;
        }
        out[at..at + 4].copy_from_slice(&self.frames_requested.to_le_bytes());
        // Bytes 84 to 91 are reserved and zero; the checksum of bytes 0 to 91 is at 92.
        let crc = crc32c(&out[..92]);
        out[92..96].copy_from_slice(&crc.to_le_bytes());
        out
    }

    /// Reads a header from the start of `bytes`.
    pub fn decode(bytes: &[u8]) -> Result<Self, HeaderError> {
        if bytes.len() < TRACE_HEADER_BYTES {
            return Err(HeaderError::TooShort(bytes.len()));
        }
        if bytes[..8] != TRACE_MAGIC {
            return Err(HeaderError::BadMagic);
        }
        let u32_at = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let u64_at = |at: usize| {
            let mut b = [0u8; 8];
            b.copy_from_slice(&bytes[at..at + 8]);
            u64::from_le_bytes(b)
        };
        let stored = u32_at(92);
        let computed = crc32c(&bytes[..92]);
        if stored != computed {
            return Err(HeaderError::BadChecksum { stored, computed });
        }
        let h = TraceHeader {
            version: u32_at(8),
            header_bytes: u32_at(12),
            min_reader: u32_at(16),
            page_size: u32_at(20),
            flags: u32_at(24),
            descriptor_encoding: u32_at(28),
            created_unix_s: u64_at(32),
            draws: u64_at(40),
            frames: u64_at(48),
            chunks: u64_at(56),
            file_bytes: u64_at(64),
            index_offset: u64_at(72),
            frames_requested: u32_at(80),
        };
        if h.version == 0 {
            return Err(HeaderError::UnsupportedVersion(h.version));
        }
        if (h.header_bytes as usize) < TRACE_HEADER_BYTES {
            return Err(HeaderError::BadHeaderSize(h.header_bytes));
        }
        if h.min_reader > READER_VERSION {
            return Err(HeaderError::NeedsNewerReader { needs: h.min_reader, have: READER_VERSION });
        }
        Ok(h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_errors() {
        let mut h = TraceHeader::new();
        h.draws = 6000;
        h.frames = 3;
        h.flags = FLAG_FINISHED | FLAG_SNAPSHOT_COMPLETE;
        h.file_bytes = 10 << 30;
        let b = h.encode();
        assert_eq!(b.len(), TRACE_HEADER_BYTES);
        assert_eq!(TraceHeader::decode(&b), Ok(h));
        assert_eq!(TraceHeader::decode(&b[..50]), Err(HeaderError::TooShort(50)));
        let mut bad = b;
        bad[0] = b'X';
        assert_eq!(TraceHeader::decode(&bad), Err(HeaderError::BadMagic));
        // A flipped bit anywhere is caught by the checksum.
        let mut bad = b;
        bad[41] ^= 1;
        assert!(matches!(TraceHeader::decode(&bad), Err(HeaderError::BadChecksum { .. })));
    }

    #[test]
    fn version_rules() {
        // A header from the future that older readers cannot read: min_reader is above ours.
        let mut h = TraceHeader::new();
        h.version = 9;
        h.min_reader = 9;
        assert_eq!(TraceHeader::decode(&h.encode()), Err(HeaderError::NeedsNewerReader { needs: 9, have: READER_VERSION }));
        // A newer writer that stays readable is accepted.
        h.min_reader = 1;
        assert_eq!(TraceHeader::decode(&h.encode()).unwrap().version, 9);
        // Version 0 is refused.
        let mut z = TraceHeader::new();
        z.version = 0;
        assert_eq!(TraceHeader::decode(&z.encode()), Err(HeaderError::UnsupportedVersion(0)));
        // A header larger than ours is fine; a smaller one is not.
        let mut big = TraceHeader::new();
        big.header_bytes = 128;
        assert!(TraceHeader::decode(&big.encode()).is_ok());
        big.header_bytes = 64;
        assert_eq!(TraceHeader::decode(&big.encode()), Err(HeaderError::BadHeaderSize(64)));
    }
}
