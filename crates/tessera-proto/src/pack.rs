//! Packing of record arguments into 8-byte words.
//!
//! Two 32-bit values share a word, the first in the low half. A 64-bit value starts a new word, and
//! so does an array of items; a half-filled word is padded with zero. These rules are the whole
//! encoding: every layout in [`crate::calls`] and the other record modules follows from the order of
//! its fields.

use crate::object::ObjectId;
use crate::record::WriteError;
use core::fmt;

/// Appends argument words to a caller-supplied buffer. It never allocates.
pub struct ArgWriter<'a> {
    buf: &'a mut [u64],
    len: usize,
    half: Option<u32>,
}

impl<'a> ArgWriter<'a> {
    /// A writer at the front of `buf`.
    pub fn new(buf: &'a mut [u64]) -> Self {
        ArgWriter { buf, len: 0, half: None }
    }

    /// Words written so far, not counting a half word waiting for its partner.
    pub fn len(&self) -> usize {
        self.len
    }

    /// True when nothing was written.
    pub fn is_empty(&self) -> bool {
        self.len == 0 && self.half.is_none()
    }

    fn room(&self, n: usize) -> Result<(), WriteError> {
        let free = self.buf.len() - self.len;
        if n > free { Err(WriteError::Full { needed: n, free }) } else { Ok(()) }
    }

    /// Appends a 32-bit value.
    pub fn u32(&mut self, v: u32) -> Result<(), WriteError> {
        match self.half.take() {
            Some(lo) => {
                self.room(1)?;
                self.buf[self.len] = u64::from(lo) | (u64::from(v) << 32);
                self.len += 1;
            }
            None => {
                // Room for the word this half will end up in, so that `flush` cannot fail.
                self.room(1)?;
                self.half = Some(v);
            }
        }
        Ok(())
    }

    /// Appends a 64-bit value in a word of its own.
    pub fn u64(&mut self, v: u64) -> Result<(), WriteError> {
        self.flush();
        self.room(1)?;
        self.buf[self.len] = v;
        self.len += 1;
        Ok(())
    }

    /// Ends a half-filled word, padding it with zero.
    pub fn flush(&mut self) {
        if let Some(lo) = self.half.take() {
            self.buf[self.len] = u64::from(lo);
            self.len += 1;
        }
    }

    /// Appends whole words.
    pub fn words(&mut self, w: &[u64]) -> Result<(), WriteError> {
        self.flush();
        self.room(w.len())?;
        self.buf[self.len..self.len + w.len()].copy_from_slice(w);
        self.len += w.len();
        Ok(())
    }

    /// Ends the arguments and returns how many words they take.
    pub fn finish(mut self) -> usize {
        self.flush();
        self.len
    }
}

/// Reads argument words written by [`ArgWriter`].
#[derive(Clone, Debug)]
pub struct Unpacker<'a> {
    w: &'a [u64],
    pos: usize,
    half: bool,
}

impl<'a> Unpacker<'a> {
    /// A reader at the front of `w`.
    pub fn new(w: &'a [u64]) -> Self {
        Unpacker { w, pos: 0, half: false }
    }

    /// Reads a 32-bit value.
    pub fn u32(&mut self) -> Option<u32> {
        if self.half {
            self.half = false;
            let v = (*self.w.get(self.pos)? >> 32) as u32;
            self.pos += 1;
            Some(v)
        } else {
            let v = *self.w.get(self.pos)? as u32;
            self.half = true;
            Some(v)
        }
    }

    /// Skips the rest of a half-read word.
    pub fn align(&mut self) {
        if self.half {
            self.half = false;
            self.pos += 1;
        }
    }

    /// Reads a 64-bit value.
    pub fn u64(&mut self) -> Option<u64> {
        self.align();
        let v = *self.w.get(self.pos)?;
        self.pos += 1;
        Some(v)
    }

    /// Takes `n` whole words.
    pub fn words(&mut self, n: usize) -> Option<&'a [u64]> {
        self.align();
        let end = self.pos.checked_add(n)?;
        let s = self.w.get(self.pos..end)?;
        self.pos = end;
        Some(s)
    }

    /// `Some` when every word was used.
    pub fn finish(mut self) -> Option<()> {
        self.align();
        (self.pos == self.w.len()).then_some(())
    }
}

/// A value that has a place in a record.
pub trait Field: Sized {
    /// Appends the value.
    fn put(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError>;
    /// Reads the value.
    fn get(r: &mut Unpacker<'_>) -> Option<Self>;
    /// Calls `f` with every object id inside.
    fn visit(&self, _f: &mut dyn FnMut(ObjectId)) {}
    /// A value made from `seed`, for tests and for the synthetic trace.
    fn sample(seed: u32) -> Self;
}

impl Field for u32 {
    fn put(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(*self)
    }
    fn get(r: &mut Unpacker<'_>) -> Option<Self> {
        r.u32()
    }
    fn sample(seed: u32) -> Self {
        seed
    }
}

impl Field for i32 {
    fn put(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(*self as u32)
    }
    fn get(r: &mut Unpacker<'_>) -> Option<Self> {
        r.u32().map(|v| v as i32)
    }
    fn sample(seed: u32) -> Self {
        -(seed as i32)
    }
}

impl Field for f32 {
    fn put(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.to_bits())
    }
    fn get(r: &mut Unpacker<'_>) -> Option<Self> {
        r.u32().map(f32::from_bits)
    }
    fn sample(seed: u32) -> Self {
        seed as f32 + 0.5
    }
}

impl Field for u64 {
    fn put(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u64(*self)
    }
    fn get(r: &mut Unpacker<'_>) -> Option<Self> {
        r.u64()
    }
    fn sample(seed: u32) -> Self {
        u64::from(seed) * 0x1_0000_0001
    }
}

impl Field for ObjectId {
    fn put(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u32(self.0)
    }
    fn get(r: &mut Unpacker<'_>) -> Option<Self> {
        r.u32().map(ObjectId)
    }
    fn visit(&self, f: &mut dyn FnMut(ObjectId)) {
        if !self.is_null() {
            f(*self);
        }
    }
    fn sample(seed: u32) -> Self {
        ObjectId(0x0500_0000 | (seed & 0x00ff_ffff))
    }
}

impl<T: Field + Copy + Default, const N: usize> Field for [T; N] {
    fn put(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        self.iter().try_for_each(|v| v.put(w))
    }
    fn get(r: &mut Unpacker<'_>) -> Option<Self> {
        let mut out = [T::default(); N];
        for slot in &mut out {
            *slot = T::get(r)?;
        }
        Some(out)
    }
    fn sample(seed: u32) -> Self {
        let mut out = [T::default(); N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = T::sample(seed.wrapping_add(i as u32));
        }
        out
    }
}

/// A fixed-size element of an array inside a record. Every item takes exactly [`Item::WORDS`] words
/// and starts on a word boundary.
pub trait Item: Sized + Clone + PartialEq + fmt::Debug {
    /// Words one item takes.
    const WORDS: usize;
    /// Appends the item, ending on a word boundary.
    fn put(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError>;
    /// Reads the item from exactly [`Item::WORDS`] words.
    fn get(r: &mut Unpacker<'_>) -> Option<Self>;
    /// Calls `f` with every object id inside.
    fn visit(&self, _f: &mut dyn FnMut(ObjectId)) {}
    /// A value made from `seed`.
    fn sample(seed: u32) -> Self;
}

/// Declares a plain struct that is an [`Item`].
#[macro_export]
macro_rules! item {
    ($(#[$m:meta])* $name:ident, $words:literal, { $($(#[$fm:meta])* $f:ident : $t:ty),* $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct $name { $($(#[$fm])* pub $f: $t),* }
        impl $crate::pack::Item for $name {
            const WORDS: usize = $words;
            fn put(&self, w: &mut $crate::pack::ArgWriter<'_>) -> Result<(), $crate::record::WriteError> {
                $($crate::pack::Field::put(&self.$f, w)?;)*
                w.flush();
                Ok(())
            }
            fn get(r: &mut $crate::pack::Unpacker<'_>) -> Option<Self> {
                $(let $f = <$t as $crate::pack::Field>::get(r)?;)*
                r.align();
                Some($name { $($f),* })
            }
            fn visit(&self, f: &mut dyn FnMut($crate::object::ObjectId)) {
                $($crate::pack::Field::visit(&self.$f, f);)*
                let _ = f;
            }
            fn sample(seed: u32) -> Self {
                let mut n = 0u32;
                $(let $f = <$t as $crate::pack::Field>::sample(seed.wrapping_add({ n += 1; n }));)*
                let _ = n;
                $name { $($f),* }
            }
        }
    };
}

/// An array of items in a record: either typed values the writer holds, or the words as read.
pub enum Items<'a, T: Item> {
    /// Values to encode.
    Typed(&'a [T]),
    /// Encoded items: `count` of [`Item::WORDS`] words each.
    Wire {
        /// The words.
        words: &'a [u64],
        /// How many items they hold.
        count: usize,
    },
}

impl<T: Item> Clone for Items<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: Item> Copy for Items<'_, T> {}

impl<'a, T: Item> Items<'a, T> {
    /// How many items.
    pub fn len(&self) -> usize {
        match self {
            Items::Typed(s) => s.len(),
            Items::Wire { count, .. } => *count,
        }
    }

    /// True for no items.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Item `i`.
    pub fn get(&self, i: usize) -> Option<T> {
        match self {
            Items::Typed(s) => s.get(i).cloned(),
            Items::Wire { words, count } => {
                if i >= *count {
                    return None;
                }
                let mut r = Unpacker::new(&words[i * T::WORDS..(i + 1) * T::WORDS]);
                T::get(&mut r)
            }
        }
    }

    /// The items in order.
    pub fn iter(&self) -> ItemIter<'a, T> {
        ItemIter { items: *self, at: 0 }
    }

    /// Appends the items (after the caller wrote their count).
    pub fn put_all(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.flush();
        match self {
            Items::Typed(s) => s.iter().try_for_each(|i| i.put(w)),
            Items::Wire { words, .. } => w.words(words),
        }
    }

    /// Takes `count` items from `r`.
    pub fn read(r: &mut Unpacker<'a>, count: usize) -> Option<Self> {
        let words = r.words(count.checked_mul(T::WORDS)?)?;
        Some(Items::Wire { words, count })
    }

    /// Calls `f` with every object id inside.
    pub fn visit(&self, f: &mut dyn FnMut(ObjectId)) {
        for item in self.iter() {
            item.visit(f);
        }
    }
}

impl<T: Item> PartialEq for Items<'_, T> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl<T: Item> fmt::Debug for Items<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// The iterator of [`Items`].
pub struct ItemIter<'a, T: Item> {
    items: Items<'a, T>,
    at: usize,
}

impl<T: Item> Iterator for ItemIter<'_, T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        let v = self.items.get(self.at)?;
        self.at += 1;
        Some(v)
    }
}

/// Bytes in a record, padded with zero to whole words.
#[derive(Clone, Copy)]
pub enum Blob<'a> {
    /// Bytes to encode.
    Typed(&'a [u8]),
    /// Encoded bytes: `len` of them in `words`.
    Wire {
        /// The words.
        words: &'a [u64],
        /// The byte count.
        len: usize,
    },
}

impl<'a> Blob<'a> {
    /// How many bytes.
    pub fn len(&self) -> usize {
        match self {
            Blob::Typed(s) => s.len(),
            Blob::Wire { len, .. } => *len,
        }
    }

    /// True for no bytes.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Byte `i`.
    pub fn byte(&self, i: usize) -> Option<u8> {
        match self {
            Blob::Typed(s) => s.get(i).copied(),
            Blob::Wire { words, len } => (i < *len).then(|| (words[i / 8] >> (8 * (i % 8))) as u8),
        }
    }

    /// The bytes in order.
    pub fn iter(&self) -> impl Iterator<Item = u8> + '_ {
        (0..self.len()).map_while(|i| self.byte(i))
    }

    /// Words the bytes take.
    pub const fn words_for(len: usize) -> usize {
        len.div_ceil(8)
    }

    /// Appends the bytes (after the caller wrote their length).
    pub fn put_all(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.flush();
        match self {
            Blob::Typed(s) => s.chunks(8).try_for_each(|c| {
                let mut b = [0u8; 8];
                b[..c.len()].copy_from_slice(c);
                w.u64(u64::from_le_bytes(b))
            }),
            Blob::Wire { words, .. } => w.words(words),
        }
    }

    /// Takes `len` bytes from `r`.
    pub fn read(r: &mut Unpacker<'a>, len: usize) -> Option<Self> {
        let words = r.words(Self::words_for(len))?;
        Some(Blob::Wire { words, len })
    }
}

impl PartialEq for Blob<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl fmt::Debug for Blob<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Blob({} bytes)", self.len())
    }
}

/// An array of 32-bit values in a record, two to a word.
#[derive(Clone, Copy)]
pub enum Words32<'a> {
    /// Values to encode.
    Typed(&'a [u32]),
    /// Encoded values: `count` of them in `words`.
    Wire {
        /// The words.
        words: &'a [u64],
        /// How many values.
        count: usize,
    },
}

impl<'a> Words32<'a> {
    /// How many values.
    pub fn len(&self) -> usize {
        match self {
            Words32::Typed(s) => s.len(),
            Words32::Wire { count, .. } => *count,
        }
    }

    /// True for no values.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Value `i`.
    pub fn get(&self, i: usize) -> Option<u32> {
        match self {
            Words32::Typed(s) => s.get(i).copied(),
            Words32::Wire { words, count } => (i < *count).then(|| (words[i / 2] >> (32 * (i % 2))) as u32),
        }
    }

    /// The values in order.
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.len()).map_while(|i| self.get(i))
    }

    /// Words `count` values take.
    pub const fn words_for(count: usize) -> usize {
        count.div_ceil(2)
    }

    /// Appends the values (after the caller wrote their count).
    pub fn put_all(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.flush();
        match self {
            Words32::Typed(s) => {
                s.iter().try_for_each(|v| w.u32(*v))?;
                w.flush();
                Ok(())
            }
            Words32::Wire { words, .. } => w.words(words),
        }
    }

    /// Takes `count` values from `r`.
    pub fn read(r: &mut Unpacker<'a>, count: usize) -> Option<Self> {
        let words = r.words(Self::words_for(count))?;
        Some(Words32::Wire { words, count })
    }
}

impl PartialEq for Words32<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl fmt::Debug for Words32<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    item!(
        /// A test item.
        Pair, 2, { a: u32, b: ObjectId, c: u64 }
    );

    #[test]
    fn halves_share_a_word() {
        let mut buf = [0u64; 8];
        let mut w = ArgWriter::new(&mut buf);
        w.u32(1).unwrap();
        w.u32(2).unwrap();
        w.u32(3).unwrap();
        w.u64(9).unwrap();
        let n = w.finish();
        assert_eq!(n, 3);
        assert_eq!(buf[0], 1 | 2 << 32);
        assert_eq!(buf[1], 3);
        assert_eq!(buf[2], 9);
        let mut r = Unpacker::new(&buf[..3]);
        assert_eq!((r.u32(), r.u32(), r.u32(), r.u64()), (Some(1), Some(2), Some(3), Some(9)));
        assert!(r.finish().is_some());
    }

    #[test]
    fn full_buffer_is_reported() {
        let mut buf = [0u64; 1];
        let mut w = ArgWriter::new(&mut buf);
        w.u32(1).unwrap();
        w.u32(2).unwrap();
        assert!(matches!(w.u32(3), Err(WriteError::Full { .. })));
    }

    #[test]
    fn items_blobs_and_words() {
        let items = [Pair { a: 1, b: ObjectId(5), c: 6 }, Pair { a: 2, b: ObjectId(7), c: 8 }];
        let mut buf = [0u64; 32];
        let mut w = ArgWriter::new(&mut buf);
        Items::Typed(&items).put_all(&mut w).unwrap();
        Blob::Typed(b"hello world").put_all(&mut w).unwrap();
        Words32::Typed(&[10, 11, 12]).put_all(&mut w).unwrap();
        let n = w.finish();
        assert_eq!(n, 4 + 2 + 2);
        let mut r = Unpacker::new(&buf[..n]);
        let got = Items::<Pair>::read(&mut r, 2).unwrap();
        assert_eq!(got, Items::Typed(&items));
        let blob = Blob::read(&mut r, 11).unwrap();
        assert_eq!(blob, Blob::Typed(b"hello world"));
        let words = Words32::read(&mut r, 3).unwrap();
        assert_eq!(words, Words32::Typed(&[10, 11, 12]));
        assert!(r.finish().is_some());
        let mut ids = 0;
        got.visit(&mut |_| ids += 1);
        assert_eq!(ids, 2);
        assert_eq!(<Pair as Item>::WORDS, 2);
    }
}
