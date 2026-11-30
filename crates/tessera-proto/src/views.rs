//! Descriptor views and markers (opcodes `0x0400` to `0x05ff`).
//!
//! VIctory does not write the console's descriptor records into descriptor heap memory. A
//! `CreateShaderResourceView` and its kin write a 12-byte record `[tag, a, b]` (see
//! [`ViewRecord`]) that either names an entry of VIctory's view table or holds the view whole. A
//! trace keeps descriptor heap memory as plain memory, so the records are in the page data, and keeps
//! the table here: a [`DefineView`] per entry, a [`DefineShape`] per shape of placed view. With both
//! a replayer turns any record in heap memory back into a view description. `docs/trace-format.md`
//! section 9 has the rules.

use crate::calls::Call;
use crate::object::ObjectId;
use crate::pack::{ArgWriter, Field, Unpacker, Words32};
use crate::record::{Opcode, WriteError};

/// The first word of a view record: the bytes `vVIE` (`descriptor.rs` `VIEW_TAG`).
pub const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");

/// The descriptor encoding number in the file header for VIctory's records.
pub const ENCODING_VICTORY_V1: u32 = 1;

/// Bits of the generation word that hold the record kind (`descriptor.rs` `KIND_SHIFT`).
pub const KIND_SHIFT: u32 = 30;
/// Bits of a constant buffer view's address in its record.
pub const CONSTANT_ADDRESS_BITS: u32 = 47;
/// Bits of a placed view's address in its record.
pub const PLACED_ADDRESS_BITS: u32 = 40;

/// What a 12-byte view record in heap memory says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewRecord {
    /// Entry `index` of the view table, valid while the entry's generation is `generation`.
    Entry {
        /// The table index.
        index: u32,
        /// The generation.
        generation: u32,
    },
    /// A constant buffer view held whole.
    Constant {
        /// Address of the constants.
        address: u64,
        /// Size in bytes.
        size: u32,
    },
    /// A view of memory the title placed, held as the address and a [`DefineShape`] number.
    Placed {
        /// The shape number.
        shape: u32,
        /// The address.
        address: u64,
    },
}

const GENERATION_MASK: u32 = (1 << KIND_SHIFT) - 1;

impl ViewRecord {
    /// Reads the three words of a record. `None` when the tag is not [`VIEW_TAG`] or the kind is
    /// unknown.
    pub fn decode(words: [u32; 3]) -> Option<Self> {
        if words[0] != VIEW_TAG {
            return None;
        }
        let (a, b) = (words[1], words[2]);
        let payload = u64::from(b & GENERATION_MASK) << 32 | u64::from(a);
        match b >> KIND_SHIFT {
            0 => Some(ViewRecord::Entry { index: a, generation: b }),
            1 => {
                let address = payload & ((1 << CONSTANT_ADDRESS_BITS) - 1);
                let code = (payload >> CONSTANT_ADDRESS_BITS) as u32;
                let size = if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 };
                Some(ViewRecord::Constant { address, size })
            }
            2 => Some(ViewRecord::Placed {
                shape: (payload >> PLACED_ADDRESS_BITS) as u32,
                address: payload & ((1 << PLACED_ADDRESS_BITS) - 1),
            }),
            _ => None,
        }
    }

    /// The three words of the record. `None` when the value does not fit the record (an address
    /// past 47 or 40 bits, a size that has no code, a shape number past 22 bits).
    pub fn encode(&self) -> Option<[u32; 3]> {
        let kind_words = |kind: u32, payload: u64| [VIEW_TAG, payload as u32, kind << KIND_SHIFT | (payload >> 32) as u32];
        match *self {
            ViewRecord::Entry { index, generation } => (generation >> KIND_SHIFT == 0).then_some([VIEW_TAG, index, generation]),
            ViewRecord::Constant { address, size } => {
                if address >> CONSTANT_ADDRESS_BITS != 0 {
                    return None;
                }
                let code = if size < 1 << 14 {
                    u64::from(size)
                } else if size.is_multiple_of(256) && size >> 8 < 1 << 14 {
                    1 << 14 | u64::from(size >> 8)
                } else {
                    return None;
                };
                Some(kind_words(1, code << CONSTANT_ADDRESS_BITS | address))
            }
            ViewRecord::Placed { shape, address } => {
                if address >> PLACED_ADDRESS_BITS != 0 || shape >= 1 << 22 {
                    return None;
                }
                Some(kind_words(2, u64::from(shape) << PLACED_ADDRESS_BITS | address))
            }
        }
    }
}

/// The kinds of [`DefineView::kind`].
pub mod view_kind {
    /// Constant buffer: payload `[address low, address high, size]`.
    pub const CONSTANT: u32 = 0;
    /// Shader resource of `resource`; payload the 10 description words when `has_desc`.
    pub const SHADER: u32 = 1;
    /// Unordered access of `resource` with counter `counter`; payload as `SHADER`.
    pub const UNORDERED: u32 = 2;
    /// Sampler; payload the 13 description words.
    pub const SAMPLER: u32 = 3;
    /// The console's sampler; payload the 27 description words.
    pub const CONSOLE_SAMPLER: u32 = 4;
    /// A view of placed memory: payload `[unordered, 14 resource description words, 16 view words]`.
    pub const PLACED: u32 = 5;
}

/// An entry of the view table: what table entry `index` means while its generation is `generation`.
/// Every entry live at the start gets one before `CaptureStart`; entries made later get one when
/// they are made. A resource released bumps the generation of its entries, and the entry is defined
/// again when it is reused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DefineView<'a> {
    /// Table index.
    pub index: u32,
    /// Generation (below 2^30).
    pub generation: u32,
    /// A [`view_kind`].
    pub kind: u32,
    /// The resource, or null.
    pub resource: ObjectId,
    /// The counter resource of an unordered access view, or null.
    pub counter: ObjectId,
    /// 1 when the payload holds a description.
    pub has_desc: u32,
    /// The payload.
    pub payload: Words32<'a>,
}

impl<'a> Call<'a> for DefineView<'a> {
    const OPCODE: Opcode = Opcode::DefineView;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.index)?;
        w.u32(self.generation)?;
        w.u32(self.kind)?;
        self.resource.put(w)?;
        self.counter.put(w)?;
        w.u32(self.has_desc)?;
        w.u32(self.payload.len() as u32)?;
        self.payload.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let index = r.u32()?;
        let generation = r.u32()?;
        let kind = r.u32()?;
        let resource = ObjectId::get(&mut r)?;
        let counter = ObjectId::get(&mut r)?;
        let has_desc = r.u32()?;
        let n = r.u32()? as usize;
        let payload = Words32::read(&mut r, n)?;
        r.finish()?;
        Some(DefineView { index, generation, kind, resource, counter, has_desc, payload })
    }
    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        self.resource.visit(f);
        self.counter.visit(f);
    }
}

crate::fixed_calls! {
    /// A shape of placed views: the description of a view of placed memory without its address.
    /// `resource_desc` is the 14 words of the resource description, `rest` the 14 words of the view
    /// description that are not the address (view words 0 to 9 and 12 to 15).
    DefineShape = DefineShape { shape: u32, unordered: u32, resource_desc: [u32; 14], rest: [u32; 14] }
    /// The recorded window starts: state before this record, calls after it. `clock_origin_ns` is the
    /// monotonic clock reading that timestamps count from.
    CaptureStart = CaptureStart { clock_origin_ns: u64, frames_requested: u32 }
    /// The recorded window ends.
    CaptureEnd = CaptureEnd {}
}

/// The indexed and compact encodings of a placed SRV or UAV describe the same view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedView {
    /// True for an unordered access view.
    pub unordered: bool,
    /// Resource description words.
    pub resource: [u32; 14],
    /// Extended shader or unordered view description.
    pub desc: [u32; 16],
}

impl PlacedView {
    /// Number of words in the indexed view payload.
    pub const WORDS: usize = 31;

    /// Packs the payload of an indexed placed view.
    pub fn encode(self) -> [u32; Self::WORDS] {
        let mut words = [0; Self::WORDS];
        words[0] = u32::from(self.unordered);
        words[1..15].copy_from_slice(&self.resource);
        words[15..].copy_from_slice(&self.desc);
        words
    }

    /// Decodes the payload of an indexed placed view.
    pub fn decode(words: Words32<'_>) -> Option<Self> {
        if words.len() != Self::WORDS {
            return None;
        }
        let unordered = match words.get(0)? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let resource = core::array::from_fn(|i| words.get(i + 1).unwrap());
        let desc = core::array::from_fn(|i| words.get(i + 15).unwrap());
        Some(Self { unordered, resource, desc })
    }

    /// Rejoins the compact shape and an address from a heap record.
    pub fn from_shape(shape: &DefineShape, address: u64) -> Self {
        let mut desc = [0; 16];
        desc[..10].copy_from_slice(&shape.rest[..10]);
        desc[10] = address as u32;
        desc[11] = (address >> 32) as u32;
        desc[12..].copy_from_slice(&shape.rest[10..]);
        Self { unordered: shape.unordered != 0, resource: shape.resource_desc, desc }
    }

    /// Reassembles the 64-bit address from words 10 and 11 of the placed view description.
    pub fn address(self) -> u64 {
        u64::from(self.desc[10]) | (u64::from(self.desc[11]) << 32)
    }

    /// The prefix shared with ordinary SRVs and UAVs.
    pub fn prefix(&self) -> &[u32; 10] {
        self.desc.first_chunk().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_through_victory_rules() {
        let e = ViewRecord::Entry { index: 7, generation: 3 };
        assert_eq!(ViewRecord::decode(e.encode().unwrap()), Some(e));
        for size in [0u32, 255, 16383, 16384, 16640, 1 << 20] {
            let c = ViewRecord::Constant { address: 0x7fff_ffff_ffff, size };
            let words = c.encode();
            if size >= 16384 && size % 256 != 0 {
                assert!(words.is_none());
            } else {
                assert_eq!(ViewRecord::decode(words.unwrap()), Some(c), "size {size}");
            }
        }
        assert!(ViewRecord::Constant { address: 1 << 47, size: 16 }.encode().is_none());
        let p = ViewRecord::Placed { shape: 5, address: 0xff_ffff_f000 };
        assert_eq!(ViewRecord::decode(p.encode().unwrap()), Some(p));
        assert!(ViewRecord::Placed { shape: 1 << 22, address: 0 }.encode().is_none());
        assert_eq!(ViewRecord::decode([0, 1, 2]), None);
        // Kind 3 is not defined.
        assert_eq!(ViewRecord::decode([VIEW_TAG, 1, 3 << 30]), None);
    }

    #[test]
    fn tag_is_the_four_bytes() {
        assert_eq!(VIEW_TAG.to_le_bytes(), *b"vVIE");
    }

    #[test]
    fn placed_payload_matches_the_indexed_and_compact_wire_layouts() {
        let resource = core::array::from_fn(|i| 0x100 + i as u32);
        let desc = core::array::from_fn(|i| 0x200 + i as u32);
        let words = [
            1, 0x100, 0x101, 0x102, 0x103, 0x104, 0x105, 0x106, 0x107, 0x108, 0x109, 0x10a, 0x10b,
            0x10c, 0x10d, 0x200, 0x201, 0x202, 0x203, 0x204, 0x205, 0x206, 0x207, 0x208, 0x209,
            0x20a, 0x20b, 0x20c, 0x20d, 0x20e, 0x20f,
        ];
        let view = PlacedView { unordered: true, resource, desc };
        assert_eq!(view.encode(), words);
        let record = DefineView {
            index: 4, generation: 2, kind: view_kind::PLACED, resource: ObjectId::NULL,
            counter: ObjectId::NULL, has_desc: 1, payload: Words32::Typed(&words),
        };
        let mut buffer = [0; 32];
        let mut writer = ArgWriter::new(&mut buffer);
        record.encode(&mut writer).unwrap();
        let used = writer.finish();
        let wire = DefineView::decode(&buffer[..used]).unwrap();
        assert_eq!(PlacedView::decode(wire.payload), Some(view));
        assert_eq!(PlacedView::decode(Words32::Typed(&words[..30])), None);
        let rest = [0x200, 0x201, 0x202, 0x203, 0x204, 0x205, 0x206, 0x207, 0x208, 0x209, 0x20c, 0x20d, 0x20e, 0x20f];
        let shape = DefineShape { shape: 9, unordered: 1, resource_desc: resource, rest };
        assert_eq!(view.address(), 0x0000_020b_0000_020a);
        assert_eq!(PlacedView::from_shape(&shape, view.address()), view);
    }

    #[test]
    fn define_view_round_trips() {
        let desc = [1u32, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        let d = DefineView {
            index: 4,
            generation: 2,
            kind: view_kind::SHADER,
            resource: ObjectId::new(crate::object::ObjectKind::Resource, 8).unwrap(),
            counter: ObjectId::NULL,
            has_desc: 1,
            payload: Words32::Typed(&desc),
        };
        let mut buf = [0u64; 32];
        let mut w = ArgWriter::new(&mut buf);
        d.encode(&mut w).unwrap();
        let n = w.finish();
        assert_eq!(DefineView::decode(&buf[..n]), Some(d));
        assert_eq!(DefineView::decode(&buf[..n - 1]), None);
    }
}
