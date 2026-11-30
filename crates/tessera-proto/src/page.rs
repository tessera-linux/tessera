//! The page of the pool (architecture section 5.1 and 5.2).

/// The size of one page in bytes. It is the console's page size and the granule in which the pool maps.
pub const PAGE_SIZE: u64 = 64 * 1024;

/// The base-2 logarithm of [`PAGE_SIZE`].
pub const PAGE_SHIFT: u32 = 16;

/// The index of a page inside one class of the pool. Page `n` covers bytes `n * 64 KiB` to
/// `(n + 1) * 64 KiB` of that class's allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct PageIndex(pub u32);

impl PageIndex {
    /// The byte offset of the start of this page inside its class's allocation.
    pub const fn byte_offset(self) -> u64 {
        (self.0 as u64) << PAGE_SHIFT
    }

    /// The page that holds the byte at `offset`.
    pub const fn containing(offset: u64) -> Self {
        PageIndex((offset >> PAGE_SHIFT) as u32)
    }
}

/// Which kind of driver memory backs a page (architecture section 5.2).
///
/// `S` is the driver's system memory: correct for every use. `V` is video memory the CPU can map:
/// fast to write, extremely slow to read, so only for allocations the CPU never reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum PageClass {
    /// System memory.
    S = 0,
    /// Video memory the CPU can map.
    V = 1,
}

impl PageClass {
    /// Both classes, in numeric order.
    pub const ALL: [PageClass; 2] = [PageClass::S, PageClass::V];

    /// The class with numeric value `v`, or `None`.
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(PageClass::S),
            1 => Some(PageClass::V),
            _ => None,
        }
    }

    /// The index of this class in an array of two.
    pub const fn index(self) -> usize {
        self as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn sizes() {
        assert_eq!(PAGE_SIZE, 65536);
        assert_eq!(1u64 << PAGE_SHIFT, PAGE_SIZE);
        assert_eq!(size_of::<PageIndex>(), 4);
        assert_eq!(align_of::<PageIndex>(), 4);
        assert_eq!(size_of::<PageClass>(), 1);
    }

    #[test]
    fn offsets() {
        assert_eq!(PageIndex(3).byte_offset(), 3 * 65536);
        assert_eq!(PageIndex::containing(3 * 65536 + 5), PageIndex(3));
        assert_eq!(PageClass::from_u32(1), Some(PageClass::V));
        assert_eq!(PageClass::from_u32(2), None);
    }
}
