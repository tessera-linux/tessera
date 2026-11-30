//! A PNG encoder with no dependency: stored (uncompressed) deflate blocks, 8-bit RGBA. Large and
//! simple, which suits test images. Also a PPM writer.

use crate::stats::Image;
use std::io::Write;
use std::path::{Path, PathBuf};

fn crc32(chunks: &[&[u8]]) -> u32 {
    let mut table = [0u32; 256];
    for (n, t) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    let mut c = 0xFFFF_FFFFu32;
    for part in chunks {
        for &b in *part {
            c = table[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    c ^ 0xFFFF_FFFF
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += u32::from(x);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(kind);
    out.extend(data);
    out.extend(crc32(&[kind, data]).to_be_bytes());
}

/// The PNG bytes of an RGBA8 image (`bytes_per_pixel` 4), or `None` for other formats.
pub fn encode_rgba(img: &Image) -> Option<Vec<u8>> {
    if img.bytes_per_pixel != 4 {
        return None;
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let mut raw = Vec::with_capacity(h * (w * 4 + 1));
    for row in img.pixels.chunks(w * 4).take(h) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    if raw.is_empty() {
        z.extend([1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(b) = blocks.next() {
        z.push(u8::from(blocks.peek().is_none()));
        z.extend((b.len() as u16).to_le_bytes());
        z.extend((!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    z.extend(adler32(&raw).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(img.width.to_be_bytes());
    ihdr.extend(img.height.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    Some(out)
}

/// Writes `name.png` (RGBA8) or `name.ppm` (anything else is written as 8-bit grey of the first byte
/// of each pixel) under `dir`.
pub fn write_image(dir: &Path, name: &str, img: &Image) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    if let Some(png) = encode_rgba(img) {
        let p = dir.join(format!("{name}.png"));
        std::fs::write(&p, png)?;
        return Ok(p);
    }
    let p = dir.join(format!("{name}.ppm"));
    let mut f = std::fs::File::create(&p)?;
    write!(f, "P6\n{} {}\n255\n", img.width, img.height)?;
    let bpp = img.bytes_per_pixel as usize;
    for px in img.pixels.chunks(bpp.max(1)) {
        let g = px[0];
        f.write_all(&[g, g, g])?;
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_and_adler_known_values() {
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn a_small_png_has_the_right_shape() {
        let img = Image { width: 2, height: 2, bytes_per_pixel: 4, pixels: vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 1, 2, 3, 4] };
        let p = encode_rgba(&img).unwrap();
        assert_eq!(&p[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&p[12..16], b"IHDR");
        assert_eq!(&p[p.len() - 8..p.len() - 4], b"IEND");
        let big = Image { width: 300, height: 300, bytes_per_pixel: 4, pixels: vec![7; 300 * 300 * 4] };
        assert!(encode_rgba(&big).unwrap().len() > 300 * 300 * 4);
    }
}
