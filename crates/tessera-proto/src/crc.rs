//! CRC-32C (Castagnoli), the checksum of trace chunks. Slice-by-8, no tables outside the binary, no
//! dependencies. Check value: the CRC of the ASCII bytes `123456789` is `0xE3069283`.

const POLY: u32 = 0x82F6_3B78;

const fn build() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ POLY } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut n = 1;
    while n < 8 {
        let mut i = 0;
        while i < 256 {
            let prev = t[n - 1][i];
            t[n][i] = (prev >> 8) ^ t[0][(prev & 0xff) as usize];
            i += 1;
        }
        n += 1;
    }
    t
}

static TABLE: [[u32; 256]; 8] = build();

/// A running CRC-32C.
#[derive(Clone, Copy, Debug)]
pub struct Crc32c(u32);

impl Default for Crc32c {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32c {
    /// A CRC of no bytes.
    pub const fn new() -> Self {
        Crc32c(!0)
    }

    /// Adds `data`.
    pub fn update(&mut self, data: &[u8]) {
        let mut crc = self.0;
        let mut rest = data;
        while let Some((head, tail)) = rest.split_first_chunk::<8>() {
            let lo = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) ^ crc;
            let hi = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
            crc = TABLE[7][(lo & 0xff) as usize]
                ^ TABLE[6][((lo >> 8) & 0xff) as usize]
                ^ TABLE[5][((lo >> 16) & 0xff) as usize]
                ^ TABLE[4][(lo >> 24) as usize]
                ^ TABLE[3][(hi & 0xff) as usize]
                ^ TABLE[2][((hi >> 8) & 0xff) as usize]
                ^ TABLE[1][((hi >> 16) & 0xff) as usize]
                ^ TABLE[0][(hi >> 24) as usize];
            rest = tail;
        }
        for &b in rest {
            crc = (crc >> 8) ^ TABLE[0][((crc ^ b as u32) & 0xff) as usize];
        }
        self.0 = crc;
    }

    /// The CRC of everything added so far.
    pub const fn finish(&self) -> u32 {
        !self.0
    }
}

/// The CRC-32C of `data`.
pub fn crc32c(data: &[u8]) -> u32 {
    let mut c = Crc32c::new();
    c.update(data);
    c.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_value() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(b""), 0);
    }

    #[test]
    fn split_updates_agree() {
        let data: [u8; 100] = core::array::from_fn(|i| (i * 7 + 3) as u8);
        let whole = crc32c(&data);
        for cut in [0, 1, 7, 8, 9, 50, 99, 100] {
            let mut c = Crc32c::new();
            c.update(&data[..cut]);
            c.update(&data[cut..]);
            assert_eq!(c.finish(), whole, "cut {cut}");
        }
    }
}
