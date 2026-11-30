//! Views that need no table entry: constant buffer views and views of placed memory.
//!
//! The title makes about 24,000 view definitions a present in the world. A constant buffer view names the address its
//! constants have in that frame, and a view of placed memory names the address it was placed at, so neither repeats
//! from one frame to the next and the deduplication in `view_dedup.rs` cannot fold them. `tessera-proto`
//! `ViewRecord` can hold both whole in the 12 bytes of the slot: [`ViewRecord::Constant`] holds the address and size,
//! [`ViewRecord::Placed`] holds the address and the number of a shape, a `DefineShape` record sent once per description
//! without its address. The native side then keeps one table entry for neither.
//!
//! `TESSERA_VIEW_INLINE`: unset or any value but those below, both on; `0`, both off (every view is a table entry, as before);
//! `constant`, only constant buffer views; `placed`, only views of placed memory. Read once.

use std::collections::HashMap;
use tessera_proto::views::{PLACED_ADDRESS_BITS, PlacedView};

/// Most shapes kept. Past this a view of a new shape is a table entry. The record holds 2^22 shape numbers.
// shortcut: the number is a guess (a key is 116 bytes, so this is about 30 MiB here and as much on the native side). Past it
// every placed view of a new shape grows the native table, as without this module.
pub(crate) const MAX_SHAPES: usize = 1 << 18;

/// The slots of the per-kind counters: the `view_kind` values 0 to 5, then the render target (6) and depth target (7) kinds
/// that `definitions.rs` `set_target` uses.
pub(crate) const KINDS: usize = 8;

/// Names of the counter slots, in order.
pub(crate) const KIND_NAMES: [&str; KINDS] = ["constant", "shader", "unordered", "sampler", "console-sampler", "placed", "target-rtv", "target-dsv"];

/// A placed view without its address: unordered, the resource description words, the view description words but the two that
/// hold the address (10 and 11).
pub(crate) type ShapeKey = (bool, [u32; 14], [u32; 14]);

/// What one kind of view did since the start.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct KindStats {
    /// Calls that made a definition (the handle was not null).
    pub seen: u64,
    /// Answered with the index of an identical earlier definition (`view_dedup.rs`).
    pub hits: u64,
    /// Table entries made: `DefineView` records sent.
    pub entries: u64,
    /// Written whole into the slot with no table entry.
    pub inline: u64,
    /// Kinds that are inlined, that did not fit and became table entries (or were found in the dedup map first).
    pub unfit: u64,
}

pub(crate) struct ViewInline {
    pub constant: bool,
    pub placed: bool,
    /// Padding words are left out of the shape key.
    pub padding: bool,
    shape_cap: usize,
    shapes: HashMap<ShapeKey, u32>,
    pub stats: [KindStats; KINDS],
    /// Shapes found again.
    pub shape_hits: u64,
    /// Views of a new shape that were table entries because the shapes were full.
    pub shape_full: u64,
    /// Placed views that had a padding word set (which the key leaves out).
    pub padding_set: u64,
}

/// `(constant, placed)` for a value of `TESSERA_VIEW_INLINE`.
pub(crate) fn mode(value: Option<&str>) -> (bool, bool) {
    match value.map(str::trim) {
        Some("0") => (false, false),
        Some("constant") => (true, false),
        Some("placed") => (false, true),
        _ => (true, true),
    }
}

impl Default for ViewInline {
    fn default() -> Self {
        static MODE: std::sync::OnceLock<(bool, bool, bool)> = std::sync::OnceLock::new();
        let (constant, placed, padding) = *MODE.get_or_init(|| {
            let (c, p) = mode(std::env::var("TESSERA_VIEW_INLINE").ok().as_deref());
            (c, p, !std::env::var("TESSERA_PLACED_PADDING").is_ok_and(|v| v.trim() == "0"))
        });
        Self::new(constant, placed, padding, MAX_SHAPES)
    }
}

impl ViewInline {
    pub(crate) fn new(constant: bool, placed: bool, padding: bool, shape_cap: usize) -> Self {
        Self {
            constant,
            placed,
            padding,
            shape_cap: shape_cap.min(1 << 22),
            shapes: HashMap::new(),
            stats: [KindStats::default(); KINDS],
            shape_hits: 0,
            shape_full: 0,
            padding_set: 0,
        }
    }

    pub(crate) fn stat(&mut self, kind: u32) -> &mut KindStats {
        &mut self.stats[(kind as usize).min(KINDS - 1)]
    }

    /// Shapes held.
    pub(crate) fn shapes(&self) -> usize {
        self.shapes.len()
    }

    /// The key of a placed view and its address; `None` when the address needs more than 40 bits (the record holds 40).
    pub(crate) fn key_of(&mut self, view: &PlacedView) -> Option<(ShapeKey, u64)> {
        let address = view.address();
        if address >> PLACED_ADDRESS_BITS != 0 {
            return None;
        }
        let (resource, desc) = if self.padding { (resource_fields(view.resource), view_fields(view.unordered, view.desc)) } else { (view.resource, view.desc) };
        if resource != view.resource || desc != view.desc {
            self.padding_set += 1;
        }
        let mut rest = [0u32; 14];
        rest[..10].copy_from_slice(&desc[..10]);
        rest[10..].copy_from_slice(&desc[12..]);
        Some(((view.unordered, resource, rest), address))
    }

    pub(crate) fn find(&self, key: &ShapeKey) -> Option<u32> {
        self.shapes.get(key).copied()
    }

    /// The number a new shape would get; `None` when the shapes are full.
    pub(crate) fn next_shape(&self) -> Option<u32> {
        (self.shapes.len() < self.shape_cap).then_some(self.shapes.len() as u32)
    }

    /// Remembers `key` as shape `number` (the one [`next_shape`](Self::next_shape) gave).
    pub(crate) fn add(&mut self, key: ShapeKey, number: u32) {
        self.shapes.insert(key, number);
    }
}

/// A placed view's resource description: the 56 bytes of a D3D12 resource description as 14 words (Microsoft Learn,
/// `D3D12_RESOURCE_DESC`: the dimension enum at byte 0, a UINT64 alignment at byte 8, the flags at byte 48), with the two words
/// no field lies in zeroed: word 1 (bytes 4 to 7, before the 8-byte-aligned alignment) and word 13 (bytes 52 to 55, the tail that
/// rounds the struct to a multiple of 8). The renderer reads the others (`objects.rs` `resource_from_words`: words 0, 2 to 12).
pub(crate) fn resource_fields(mut resource: [u32; 14]) -> [u32; 14] {
    (resource[1], resource[13]) = (0, 0);
    resource
}

/// Words of the union of a shader resource view description that a dimension's member fills, by `D3D12_SRV_DIMENSION`
/// (0 unknown, 1 buffer, 2 1D, 3 1D array, 4 2D, 5 2D array, 6 2D multisampled, 7 2D multisampled array, 8 3D, 9 cube, 10 cube
/// array, 11 ray tracing acceleration structure). Counted from the field lists of the member structs (Microsoft Learn): buffer
/// has a UINT64 first element, a count, a stride and flags (5 words); 1D: most detailed mip, mip levels, min LOD clamp (3);
/// 1D array: those and first slice and size (5); 2D: mip, levels, plane, clamp (4); 2D array: mip, levels, first slice, size,
/// plane, clamp (6); 2D multisampled: one unused field, so none; its array: first slice, size (2); 3D and cube: mip, levels,
/// clamp (3); cube array: mip, levels, first face, count, clamp (5); acceleration structure: a UINT64 location (2).
pub(crate) const SRV_UNION_USED: [usize; 12] = [0, 5, 3, 5, 4, 6, 0, 2, 3, 3, 5, 2];

/// The same for an unordered access view description, by `D3D12_UAV_DIMENSION` (0 unknown, 1 buffer, 2 1D, 3 1D array, 4 2D, 5 2D
/// array, 6 2D multisampled, 7 2D multisampled array, 8 3D): buffer has a UINT64 first element, a count, a stride, a UINT64
/// counter offset and flags (7); 1D: mip slice (1); 1D array: mip slice, first slice, size (3); 2D: mip slice, plane (2); 2D
/// array: mip slice, first slice, size, plane (4); 2D multisampled: none; its array: first slice, size (2); 3D: mip slice,
/// first depth slice, depth size (3).
pub(crate) const UAV_UNION_USED: [usize; 9] = [0, 7, 1, 3, 2, 4, 0, 2, 3];

/// A placed view's description with the words that hold no field of its dimension zeroed. The first ten words are the host's
/// view description struct (40 bytes). A shader resource view has the format (word 0), the dimension (1), the component mapping
/// (2), then its union on byte 16 because the union holds UINT64 fields, so word 3 is padding, and the union fills words 4 to 9.
/// An unordered access view has the format, the dimension, and its union from byte 8 (word 2) to word 9. Each member fills the
/// head of the union ([`SRV_UNION_USED`], [`UAV_UNION_USED`]) and the title leaves the rest as it was. Words 10 to 15 (the
/// address and the console's own fields) are kept, and so is every word of a dimension outside the tables (including 0).
pub(crate) fn view_fields(unordered: bool, mut desc: [u32; 16]) -> [u32; 16] {
    let (start, used) = if unordered { (2, UAV_UNION_USED.get(desc[1] as usize)) } else { (4, SRV_UNION_USED.get(desc[1] as usize)) };
    if let Some(&used) = used.filter(|_| desc[1] != 0) {
        if !unordered {
            desc[3] = 0;
        }
        desc[start + used..10].fill(0);
    }
    desc
}
