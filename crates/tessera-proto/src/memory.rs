//! Typed layouts of the memory records (opcodes `0x0200` to `0x02ff`) and of the page data chunk.
//!
//! The trace describes the title's memory in terms of the title's own objects: address ranges and
//! physical pages. A **page number** is the number the title holds for a physical page, shifted right
//! by 4 (VIctory hands out multiples of 16, `xmem.rs` `FRAMES`; the title keeps `number >> 4` in 21
//! bits). A **private page id** names a 64 KiB piece of memory that has no physical page behind it (an
//! ordinary allocation); the recorder gives those ids with [`PRIVATE_PAGE_BIT`] set. Replay maps both
//! kinds to pool pages of its own choosing.

use crate::calls::Call;
use crate::pack::{ArgWriter, Items, Unpacker, Words32};
use crate::record::{Opcode, WriteError};

/// Set in the page ids of private memory (a [`Reserve`] of kind [`ReserveKind::Private`]).
pub const PRIVATE_PAGE_BIT: u32 = 0x8000_0000;

/// Bytes of one piece of page data. A page is 16 pieces.
pub const PIECE_BYTES: usize = 4096;

/// Pieces in a 64 KiB page.
pub const PIECES_PER_PAGE: usize = 16;

/// What a [`Reserve`] reserves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ReserveKind {
    /// Ordinary memory: the range is backed from the start, page `i` of it has id `first_page_id + i`.
    Private = 0,
    /// Address space that physical pages are mapped into later (a placeholder); no ids yet.
    Physical = 1,
}

impl ReserveKind {
    /// The kind with value `v`.
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(ReserveKind::Private),
            1 => Some(ReserveKind::Physical),
            _ => None,
        }
    }
}

crate::fixed_calls! {
    /// `XMemVirtualAlloc` and ordinary memory the GPU may read (descriptor heaps and upload blocks that
    /// VIctory allocates, heap memory): a range comes into existence. `kind` is a [`ReserveKind`].
    Reserve = Reserve { address: u64, size: u64, kind: u32, first_page_id: u32 }
    /// A range goes away (`VirtualFree`, a heap's memory dropped). Pages mapped in it are unmapped.
    Release = Release { address: u64, size: u64 }
    /// `XMemAllocatePhysicalPages`: `count` pages with consecutive page numbers from `first_page`.
    AllocPages = AllocPages { first_page: u32, count: u32 }
    /// `XMemFreePhysicalPages`, as runs of consecutive page numbers.
    FreePages = FreePages { first_page: u32, count: u32 }
    /// `XMemMapPhysicalPages` with no pages: `count` pages starting at `address` are unmapped.
    UnmapPages = UnmapPages { address: u64, count: u32 }
    /// The pages shown at `[from, from + len)` are shown at `to` as well. `from` 0 unmaps `to`. This is
    /// what `CopyPageMappingsBatchX` does, with the pool address resolved (`xmem.rs` `map_alias`).
    MapAlias = MapAlias { to: u64, from: u64, len: u64 }
    /// Apply the page data of `epoch` here: `chunks` chunks of kind Pages with that tag precede this
    /// record in the file. Epoch 0 is the initial snapshot.
    MemSync = MemSync { epoch: u32, chunks: u32 }
}

/// `XMemMapPhysicalPages`: `pages.len()` consecutive 64 KiB pages from `address` show the given pages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapPages<'a> {
    /// The first address.
    pub address: u64,
    /// The page numbers, one per 64 KiB.
    pub pages: Words32<'a>,
}

impl<'a> Call<'a> for MapPages<'a> {
    const OPCODE: Opcode = Opcode::MapPages;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u64(self.address)?;
        w.u32(self.pages.len() as u32)?;
        self.pages.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let address = r.u64()?;
        let n = r.u32()? as usize;
        let pages = Words32::read(&mut r, n)?;
        r.finish()?;
        Some(MapPages { address, pages })
    }
}

crate::item!(
    /// One page at one address; page 0 unmaps the address.
    ScatterEntry, 2, { address: u64, page: u32 }
);

/// `XMemMapPhysicalPagesScatter`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapScatter<'a> {
    /// The entries, applied in order.
    pub entries: Items<'a, ScatterEntry>,
}

impl<'a> Call<'a> for MapScatter<'a> {
    const OPCODE: Opcode = Opcode::MapScatter;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.entries.len() as u32)?;
        self.entries.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let n = r.u32()? as usize;
        let entries = Items::read(&mut r, n)?;
        r.finish()?;
        Some(MapScatter { entries })
    }
}

/// The header of one entry of a Pages chunk (8 bytes). The page's bytes follow: 4096 for each set bit
/// of `mask`, in ascending piece order. With [`PageEntryHeader::ZERO`] set no bytes follow and the
/// pieces named by `mask` are zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageEntryHeader {
    /// The page number or private page id.
    pub page: u32,
    /// Bit `i`: piece `i` (bytes `4096 * i` of the page) is in this entry.
    pub mask: u16,
    /// [`PageEntryHeader::ZERO`] or 0.
    pub flags: u16,
}

impl PageEntryHeader {
    /// Bytes of an encoded header.
    pub const BYTES: usize = 8;
    /// Flag: the pieces are all zero and not stored.
    pub const ZERO: u16 = 1;

    /// Bytes of data that follow the header.
    pub const fn data_bytes(&self) -> usize {
        if self.flags & Self::ZERO != 0 { 0 } else { self.mask.count_ones() as usize * PIECE_BYTES }
    }

    /// The encoded header.
    pub const fn encode(&self) -> [u8; 8] {
        let p = self.page.to_le_bytes();
        let m = self.mask.to_le_bytes();
        let f = self.flags.to_le_bytes();
        [p[0], p[1], p[2], p[3], m[0], m[1], f[0], f[1]]
    }

    /// Reads a header from the front of `b`.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..8)?;
        Some(PageEntryHeader {
            page: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            mask: u16::from_le_bytes([b[4], b[5]]),
            flags: u16::from_le_bytes([b[6], b[7]]),
        })
    }
}

/// One entry of a Pages chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageEntry<'a> {
    /// The header.
    pub header: PageEntryHeader,
    /// The stored bytes (empty for a zero entry).
    pub data: &'a [u8],
}

/// Why a Pages payload could not be walked. `at` is the byte offset inside the payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageDataError {
    /// The payload ends inside an entry.
    Truncated {
        /// Offset of the entry.
        at: usize,
    },
    /// A flag bit this version does not define.
    BadFlags {
        /// Offset of the entry.
        at: usize,
    },
    /// An entry names no pieces.
    EmptyMask {
        /// Offset of the entry.
        at: usize,
    },
}

impl core::fmt::Display for PageDataError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            PageDataError::Truncated { at } => write!(f, "page entry at payload byte {at} is cut short"),
            PageDataError::BadFlags { at } => write!(f, "page entry at payload byte {at} has unknown flags"),
            PageDataError::EmptyMask { at } => write!(f, "page entry at payload byte {at} names no pieces"),
        }
    }
}

/// Walks the entries of a Pages payload. After the first error it yields nothing more.
pub struct PageEntries<'a> {
    payload: &'a [u8],
    at: usize,
    failed: bool,
}

impl<'a> PageEntries<'a> {
    /// A walker over `payload`.
    pub fn new(payload: &'a [u8]) -> Self {
        PageEntries { payload, at: 0, failed: false }
    }
}

impl<'a> Iterator for PageEntries<'a> {
    type Item = Result<PageEntry<'a>, PageDataError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.at >= self.payload.len() {
            return None;
        }
        let at = self.at;
        let res = (|| {
            let header = PageEntryHeader::decode(&self.payload[at..]).ok_or(PageDataError::Truncated { at })?;
            if header.flags & !PageEntryHeader::ZERO != 0 {
                return Err(PageDataError::BadFlags { at });
            }
            if header.mask == 0 {
                return Err(PageDataError::EmptyMask { at });
            }
            let start = at + PageEntryHeader::BYTES;
            let end = start + header.data_bytes();
            let data = self.payload.get(start..end).ok_or(PageDataError::Truncated { at })?;
            Ok((PageEntry { header, data }, end))
        })();
        match res {
            Ok((e, end)) => {
                self.at = end;
                Some(Ok(e))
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

    #[test]
    fn page_entry_header() {
        let h = PageEntryHeader { page: 0x1234, mask: 0b101, flags: 0 };
        assert_eq!(PageEntryHeader::decode(&h.encode()), Some(h));
        assert_eq!(h.data_bytes(), 2 * PIECE_BYTES);
        let z = PageEntryHeader { page: 1, mask: 0xffff, flags: PageEntryHeader::ZERO };
        assert_eq!(z.data_bytes(), 0);
        assert_eq!(PageEntryHeader::decode(&[0; 7]), None);
    }

    #[test]
    fn walk_entries_and_damage() {
        let mut p = std::vec::Vec::new();
        p.extend_from_slice(&PageEntryHeader { page: 5, mask: 0b11, flags: 0 }.encode());
        p.extend(core::iter::repeat_n(9u8, 2 * PIECE_BYTES));
        p.extend_from_slice(&PageEntryHeader { page: 6, mask: 0xffff, flags: PageEntryHeader::ZERO }.encode());
        let got: std::vec::Vec<_> = PageEntries::new(&p).collect::<Result<_, _>>().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].data.len(), 2 * PIECE_BYTES);
        assert!(got[1].data.is_empty());
        let cut = &p[..p.len() - 10];
        assert!(PageEntries::new(cut).any(|e| e.is_err()));
        let mut bad = p.clone();
        bad[6] = 0x80;
        assert_eq!(PageEntries::new(&bad).next(), Some(Err(PageDataError::BadFlags { at: 0 })));
        let empty = PageEntryHeader { page: 1, mask: 0, flags: 0 }.encode();
        assert_eq!(PageEntries::new(&empty).next(), Some(Err(PageDataError::EmptyMask { at: 0 })));
    }

    #[test]
    fn map_records_round_trip() {
        let mut buf = [0u64; 32];
        let pages = [0x10u32, 0x11, 0x12];
        let m = MapPages { address: 0x1_0000_0000, pages: Words32::Typed(&pages) };
        let mut w = ArgWriter::new(&mut buf);
        m.encode(&mut w).unwrap();
        let n = w.finish();
        assert_eq!(MapPages::decode(&buf[..n]), Some(m));
        let es = [ScatterEntry { address: 0x1_0001_0000, page: 3 }, ScatterEntry { address: 0x1_0002_0000, page: 0 }];
        let s = MapScatter { entries: Items::Typed(&es) };
        let mut w = ArgWriter::new(&mut buf);
        s.encode(&mut w).unwrap();
        let n = w.finish();
        assert_eq!(MapScatter::decode(&buf[..n]), Some(s));
        assert_eq!(ReserveKind::from_u32(1), Some(ReserveKind::Physical));
        assert_eq!(ReserveKind::from_u32(2), None);
    }
}
