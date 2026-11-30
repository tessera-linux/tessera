//! Object ids. The shim hands every graphics object an id; records name objects by id so the
//! renderer never holds a title pointer (architecture section 6.1).

/// What an object is. The value sits in the top 8 bits of an [`ObjectId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ObjectKind {
    /// The graphics device.
    Device = 1,
    /// A command queue.
    Queue = 2,
    /// A command list.
    List = 3,
    /// A command allocator.
    Allocator = 4,
    /// A resource (buffer or texture).
    Resource = 5,
    /// A memory heap.
    Heap = 6,
    /// A descriptor heap.
    DescriptorHeap = 7,
    /// A pipeline state object.
    Pipeline = 8,
    /// A root signature.
    RootSignature = 9,
    /// A fence.
    Fence = 10,
    /// A query heap.
    QueryHeap = 11,
    /// A command signature (indirect arguments).
    CommandSignature = 12,
}

impl ObjectKind {
    /// The kind with numeric value `v`, or `None`.
    pub const fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => ObjectKind::Device,
            2 => ObjectKind::Queue,
            3 => ObjectKind::List,
            4 => ObjectKind::Allocator,
            5 => ObjectKind::Resource,
            6 => ObjectKind::Heap,
            7 => ObjectKind::DescriptorHeap,
            8 => ObjectKind::Pipeline,
            9 => ObjectKind::RootSignature,
            10 => ObjectKind::Fence,
            11 => ObjectKind::QueryHeap,
            12 => ObjectKind::CommandSignature,
            _ => return None,
        })
    }
}

/// A 32-bit object id: the kind in the top 8 bits, an index in the low 24. Index 0 of any kind is
/// valid; the id `0` as a whole (kind 0) is the null id and names no object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct ObjectId(pub u32);

impl ObjectId {
    /// The id that names no object.
    pub const NULL: ObjectId = ObjectId(0);

    /// The largest index an id can carry.
    pub const MAX_INDEX: u32 = 0x00ff_ffff;

    /// Builds an id. Returns `None` when `index` does not fit in 24 bits.
    pub const fn new(kind: ObjectKind, index: u32) -> Option<Self> {
        if index > Self::MAX_INDEX {
            return None;
        }
        Some(ObjectId(((kind as u32) << 24) | index))
    }

    /// The kind, or `None` for the null id and for an unknown kind value.
    pub const fn kind(self) -> Option<ObjectKind> {
        ObjectKind::from_u8((self.0 >> 24) as u8)
    }

    /// The index inside the kind.
    pub const fn index(self) -> u32 {
        self.0 & Self::MAX_INDEX
    }

    /// True for [`ObjectId::NULL`].
    pub const fn is_null(self) -> bool {
        self.0 == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn layout() {
        assert_eq!(size_of::<ObjectId>(), 4);
        assert_eq!(align_of::<ObjectId>(), 4);
        assert_eq!(size_of::<ObjectKind>(), 1);
    }

    #[test]
    fn round_trip() {
        let id = ObjectId::new(ObjectKind::Pipeline, 0x1234).unwrap();
        assert_eq!(id.kind(), Some(ObjectKind::Pipeline));
        assert_eq!(id.index(), 0x1234);
        assert!(!id.is_null());
        assert_eq!(ObjectId::NULL.kind(), None);
        assert!(ObjectId::new(ObjectKind::Fence, 1 << 24).is_none());
        for v in 1..=12u8 {
            assert_eq!(ObjectKind::from_u8(v).unwrap() as u8, v);
        }
        assert!(ObjectKind::from_u8(13).is_none());
    }
}
