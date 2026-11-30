//! A cheap hasher for small integer keys (object ids, addresses, slot numbers). The std `HashMap` hasher (SipHash with a
//! random seed) resists hash flooding, which nothing here needs; in live26's profile it was about 7 % of the renderer
//! thread, mostly lookups of `ObjectId` and `u64` keys made for every descriptor and draw.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;

/// Multiply-rotate mixing of integer writes. Not for keys an outside party chooses.
#[derive(Default, Clone, Copy)]
pub struct MixHasher(u64);

impl std::hash::Hasher for MixHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u64(u64::from(*b));
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }
    fn write_i32(&mut self, v: i32) {
        self.write_u64(u64::from(v as u32));
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}

/// A `HashMap` with [`MixHasher`].
pub type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<MixHasher>>;
/// A `HashSet` with [`MixHasher`].
pub type FastSet<K> = HashSet<K, BuildHasherDefault<MixHasher>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_small_keys_get_distinct_hashes_and_maps_work() {
        use std::hash::{BuildHasher, BuildHasherDefault};
        let b = BuildHasherDefault::<MixHasher>::default();
        let hs: FastSet<u64> = (0u64..10_000).map(|k| b.hash_one(k)).collect();
        assert_eq!(hs.len(), 10_000);
        let mut m: FastMap<u64, u32> = FastMap::default();
        for k in 0..1000u64 {
            m.insert(k * 0x1_0000, k as u32);
        }
        assert_eq!(m.get(&(500 * 0x1_0000)), Some(&500));
    }
}
