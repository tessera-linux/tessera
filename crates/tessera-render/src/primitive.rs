//! Console primitive topologies Vulkan lacks (`IASetPrimitiveTopology` values 6, 17, 18, 19, 20), drawn without a geometry
//! stage. The numbers are the ones the old codebase used (`victory-gpu/src/draw.rs`, `RECTANGLES` ... `QUAD_STRIP`; read there,
//! not measured here). The pipeline's `PrimitiveTopologyType` is another numbering: 19 is rectangles, 32 quads.
//!
//! | Value | Console topology | Drawn as |
//! |---|---|---|
//! | 6 | triangle fan | `TRIANGLE_FAN`, the draw as it is |
//! | 20 | quad strip | `TRIANGLE_STRIP`, the draw as it is (vertices 2k..2k+3 are quad k) |
//! | 19 | quad list | `TRIANGLE_LIST` over a generated index buffer: `(0,1,2)` and `(0,2,3)` of each four vertices |
//! | 18 | line loop | `LINE_STRIP` over a generated index buffer that ends on the first vertex again |
//! | 17 | rectangle list | three vertices a rectangle; the fourth is made on the CPU, see below |
//!
//! A rectangle list gives three corners per rectangle. The hardware adds the fourth opposite the right angle. The CPU
//! path stores four vertices in the scratch buffer ([`RectKit`]) and joins them with two indexed triangles.
//!
//! // shortcut: the fourth vertex is computed from the vertex-buffer inputs, not from the vertex shader's outputs as the hardware
//! does. That is the same for vertex shaders linear in their inputs (blits, 2D quads). Formats [`components`] does not know keep
//! the first vertex's value. On the CPU path, a vertex shader that fetches its own vertices (no stage inputs matched), a vertex
//! buffer the CPU cannot read, or a full scratch ring leaves only the first triangle.
//! The quad list's corner order (0,1,2,3 around the quad) is read from the old codebase's use as a ring order, not measured.

use ash::vk;
use std::cell::Cell;

/// Console triangle fan.
pub const TRIANGLE_FAN: u32 = 6;
/// Console rectangle list.
pub const RECT_LIST: u32 = 17;
/// Console line loop.
pub const LINE_LOOP: u32 = 18;
/// Console quad list.
pub const QUAD_LIST: u32 = 19;
/// Console quad strip.
pub const QUAD_STRIP: u32 = 20;

/// The topology rewrites are on (`TESSERA_NO_TOPOLOGY_REWRITE=1` goes back to translating only values 1 to 5 and keeping the previous
/// topology for the others).
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("TESSERA_NO_TOPOLOGY_REWRITE").is_some_and(|v| v != "0"))
}

/// What a draw needs besides the host topology.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rewrite {
    /// The draw goes out as the title gave it.
    None,
    /// Quad list: generated indices.
    Quads,
    /// Line loop: generated indices.
    Loop,
    /// Rectangle list: expanded vertices and generated indices.
    Rects,
}

/// The rewrite of a console topology value.
pub fn rewrite_of(t: u32) -> Rewrite {
    match t {
        QUAD_LIST => Rewrite::Quads,
        LINE_LOOP => Rewrite::Loop,
        RECT_LIST => Rewrite::Rects,
        _ => Rewrite::None,
    }
}

/// The host topology a console topology value is drawn with, or `None` for a value that is not translated.
pub fn host_topology(t: u32) -> Option<vk::PrimitiveTopology> {
    use vk::PrimitiveTopology as P;
    Some(match t {
        1 => P::POINT_LIST,
        2 => P::LINE_LIST,
        3 => P::LINE_STRIP,
        4 => P::TRIANGLE_LIST,
        5 => P::TRIANGLE_STRIP,
        TRIANGLE_FAN => P::TRIANGLE_FAN,
        QUAD_STRIP => P::TRIANGLE_STRIP,
        QUAD_LIST | RECT_LIST => P::TRIANGLE_LIST,
        LINE_LOOP => P::LINE_STRIP,
        _ => return None,
    })
}

/// Indices of a quad list: `(0,1,2)` and `(0,2,3)` of every four of `src`; a rest of fewer than four is dropped.
pub fn quad_indices(src: &[u32]) -> Vec<u32> {
    src.as_chunks::<4>().0.iter().flat_map(|q| [q[0], q[1], q[2], q[0], q[2], q[3]]).collect()
}

/// Indices of a line loop: `src`, then its first again; fewer than two vertices draw nothing.
pub fn loop_indices(src: &[u32]) -> Vec<u32> {
    if src.len() < 2 {
        return Vec::new();
    }
    src.iter().copied().chain(std::iter::once(src[0])).collect()
}

/// Bytes of the scratch ring: 16 MiB, one submission's rewritten draws.
const RING_BYTES: u64 = 16 << 20;

/// A host-visible ring the rewritten draws read their vertices and indices from. It starts over at each submission (the GPU is
/// idle then, as for the indirect clamp's ring) and never wraps inside one, because the commands read it only when they run.
pub struct RectKit {
    buf: crate::device::HostBuf,
    next: Cell<u64>,
}

impl RectKit {
    /// Makes the ring.
    pub fn new(dev: &crate::device::RenderDevice) -> Result<RectKit, String> {
        let buf = dev.host_buffer(RING_BYTES, vk::BufferUsageFlags::VERTEX_BUFFER | vk::BufferUsageFlags::INDEX_BUFFER).map_err(|e| e.to_string())?;
        buf.bytes_mut_unchecked().fill(0);
        Ok(RectKit { buf, next: Cell::new(0) })
    }

    /// Starts the ring over. The GPU must be idle.
    pub fn begin_submission(&self) {
        self.next.set(0);
    }

    /// `bytes` bytes of the ring, 16-aligned: the buffer, the offset and the bytes to fill; `None` when the rest is too small.
    #[allow(clippy::mut_from_ref)]
    pub fn take(&self, bytes: u64) -> Option<(vk::Buffer, u64, &mut [u8])> {
        let at = self.next.get();
        let end = at.checked_add(bytes)?;
        if end > RING_BYTES {
            return None;
        }
        self.next.set(end.next_multiple_of(16));
        Some((self.buf.buffer, at, &mut self.buf.bytes_mut_unchecked()[at as usize..end as usize]))
    }
}

/// The corner opposite the longest side in x and y. Ties and NaN keep corner 1.
/// Reference: VIctory `8ff7913`, `victory-shader/src/emit/rect.rs:24`.
pub(crate) fn right_angle(xy: [[f32; 2]; 3]) -> usize {
    let side = |i: usize, j: usize| {
        let dx = xy[i][0] - xy[j][0];
        let dy = xy[i][1] - xy[j][1];
        dx * dx + dy * dy
    };
    let (d12, d20, d01) = (side(1, 2), side(2, 0), side(0, 1));
    if d12 > d20 && d12 > d01 {
        0
    } else if d01 > d12 && d01 > d20 {
        2
    } else {
        1
    }
}

/// Expands three vertices per rectangle into the original three followed by the completed corner.
/// The first float element with two or more components supplies x and y. With no such element, the
/// right angle is vertex 1. Uncovered bytes of the new vertex come from the preceding corner.
pub fn expand_rects(src: &[u8], dst: &mut [u8], stride: usize, elements: &[(u32, u32)]) {
    if stride == 0 || stride.checked_mul(4).is_none() {
        return;
    }
    let position = elements.iter().find_map(|&(offset, format)| RectPosition::new(offset, format, stride));
    let corners = src.chunks_exact(stride * 3).map(|rect| position.map_or(1, |p| p.corner(rect, stride)));
    expand_rects_with_corners(src, dst, stride, elements, corners);
}

/// The x and y element that selects a corner for all slots of a CPU-expanded draw.
#[derive(Clone, Copy)]
pub(crate) struct RectPosition {
    offset: usize,
    kind: Kind,
}

impl RectPosition {
    pub(crate) fn new(offset: u32, format: u32, stride: usize) -> Option<Self> {
        let offset = offset as usize;
        let (n, kind) = components(format)?;
        (matches!(kind, Kind::F32 | Kind::F16) && n >= 2 && stride.saturating_sub(offset) / kind.bytes() >= 2)
            .then_some(Self { offset, kind })
    }

    pub(crate) fn corner(self, rect: &[u8], stride: usize) -> usize {
        right_angle([0, 1, 2].map(|i| {
            let bytes = &rect[i * stride + self.offset..];
            [self.kind.read(bytes, 0), self.kind.read(bytes, 1)]
        }))
    }
}

pub(crate) fn expand_rects_with_corners(src: &[u8], dst: &mut [u8], stride: usize, elements: &[(u32, u32)], corners: impl Iterator<Item = usize>) {
    if stride == 0 {
        return;
    }
    let (Some(in_rect), Some(out_rect)) = (stride.checked_mul(3), stride.checked_mul(4)) else { return };
    for ((rect, out), c) in src.chunks_exact(in_rect).zip(dst.chunks_exact_mut(out_rect)).zip(corners) {
        let v = |i: usize| &rect[i * stride..(i + 1) * stride];
        let (a, b) = ((c + 2) % 3, (c + 1) % 3);
        out[..in_rect].copy_from_slice(rect);
        let fourth = &mut out[in_rect..];
        fourth.copy_from_slice(v(a));
        for &(offset, format) in elements {
            let at = offset as usize;
            let Some((n, kind)) = components(format) else { continue };
            // Only the components inside the vertex: the rest belong to the next one.
            let inside = stride.saturating_sub(at) / kind.bytes();
            for component in 0..n.min(inside) {
                let get = |i: usize| kind.read(&v(i)[at..], component);
                let value = get(a) + get(b) - get(c);
                kind.write(&mut fourth[at..], component, value);
            }
        }
    }
}

/// Indices of a rectangle list's expanded vertices (four a rectangle): `(0,1,2)` and `(0,2,3)`.
pub fn rect_indices(rects: u32) -> Vec<u32> {
    rect_indices_for(std::iter::repeat_n(1, rects as usize))
}

/// The original triangle and a same-winding completion across the side opposite each right angle.
pub(crate) fn rect_indices_for(corners: impl Iterator<Item = usize>) -> Vec<u32> {
    corners.enumerate().flat_map(|(r, c)| {
        let [a, b] = [(c + 2) % 3, (c + 1) % 3].map(|i| i as u32);
        [0, 1, 2, a, b, 3].map(|i| r as u32 * 4 + i)
    }).collect()
}

#[derive(Clone, Copy)]
enum Kind {
    F32,
    F16,
    Unorm8,
    Unorm16,
    Snorm8,
    Snorm16,
}

/// Component count and kind of the vertex formats rectangles use.
fn components(format: u32) -> Option<(usize, Kind)> {
    Some(match format {
        2 => (4, Kind::F32),
        6 => (3, Kind::F32),
        16 => (2, Kind::F32),
        41 => (1, Kind::F32),
        10 => (4, Kind::F16),
        34 => (2, Kind::F16),
        54 => (1, Kind::F16),
        11 => (4, Kind::Unorm16),
        35 => (2, Kind::Unorm16),
        56 => (1, Kind::Unorm16),
        28 | 29 | 87 | 91 => (4, Kind::Unorm8),
        49 => (2, Kind::Unorm8),
        61 => (1, Kind::Unorm8),
        13 => (4, Kind::Snorm16),
        37 => (2, Kind::Snorm16),
        58 => (1, Kind::Snorm16),
        31 => (4, Kind::Snorm8),
        51 => (2, Kind::Snorm8),
        63 => (1, Kind::Snorm8),
        _ => return None,
    })
}

impl Kind {
    fn bytes(self) -> usize {
        match self {
            Kind::F32 => 4,
            Kind::F16 | Kind::Unorm16 | Kind::Snorm16 => 2,
            Kind::Unorm8 | Kind::Snorm8 => 1,
        }
    }

    fn read(self, at: &[u8], c: usize) -> f32 {
        let b = &at[c * self.bytes()..];
        match self {
            Kind::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Kind::F16 => half_to_f32(u16::from_le_bytes([b[0], b[1]])),
            Kind::Unorm16 => f32::from(u16::from_le_bytes([b[0], b[1]])) / 65535.0,
            Kind::Unorm8 => f32::from(b[0]) / 255.0,
            Kind::Snorm16 => (f32::from(i16::from_le_bytes([b[0], b[1]])) / 32767.0).max(-1.0),
            Kind::Snorm8 => (f32::from(b[0] as i8) / 127.0).max(-1.0),
        }
    }

    fn write(self, at: &mut [u8], c: usize, v: f32) {
        let n = self.bytes();
        let b = &mut at[c * n..(c + 1) * n];
        match self {
            Kind::F32 => b.copy_from_slice(&v.to_le_bytes()),
            Kind::F16 => b.copy_from_slice(&f32_to_half(v).to_le_bytes()),
            Kind::Unorm16 => {
                b.copy_from_slice(&((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_le_bytes())
            }
            Kind::Unorm8 => b[0] = (v.clamp(0.0, 1.0) * 255.0).round() as u8,
            Kind::Snorm16 => {
                b.copy_from_slice(&((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes())
            }
            Kind::Snorm8 => b[0] = (v.clamp(-1.0, 1.0) * 127.0).round() as i8 as u8,
        }
    }
}

fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1f);
    let man = u32::from(h & 0x3ff);
    let bits = match (exp, man) {
        (0, 0) => sign,
        // Subnormal: scale the mantissa.
        (0, m) => {
            let v = m as f32 * 2f32.powi(-24);
            return if sign != 0 { -v } else { v };
        }
        (31, m) => sign | 0x7f80_0000 | m << 13,
        (e, m) => sign | (e + 112) << 23 | m << 13,
    };
    f32::from_bits(bits)
}

fn f32_to_half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let man = bits & 0x7f_ffff;
    if exp >= 31 {
        return sign | 0x7c00; // too large: infinity
    }
    if exp <= 0 {
        if exp < -10 {
            return sign; // below half the smallest subnormal: zero
        }
        // Half subnormals are `m * 2^-24`. An f32 in this range is still
        // normal (exponent field >= 1), so its significand has the implicit
        // leading 1; shift it into the half mantissa, rounding to even.
        let sig = (1u32 << 23) | man;
        let shift = (14 - exp) as u32;
        let halfway = 1u32 << (shift - 1);
        let q = sig >> shift;
        let r = sig & ((1u32 << shift) - 1);
        let m = q + u32::from(r > halfway || (r == halfway && (q & 1) != 0));
        return sign | m as u16;
    }
    // Rounded to nearest: a carry out of the mantissa is added into the
    // exponent (`2 - 2^-12` is 2.0); at most it reaches infinity, 0x7c00.
    let half = (exp as u32) << 10;
    sign | (half + ((man + 0x1000) >> 13)) as u16
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quads_become_two_triangles_each() {
        assert_eq!(quad_indices(&[10, 11, 12, 13, 20, 21, 22, 23, 30]), vec![10, 11, 12, 10, 12, 13, 20, 21, 22, 20, 22, 23]);
        assert!(quad_indices(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn loops_end_on_the_first_vertex() {
        assert_eq!(loop_indices(&[5, 6, 7]), vec![5, 6, 7, 5]);
        assert!(loop_indices(&[5]).is_empty());
    }

    #[test]
    fn rect_indices_use_four_vertices_a_rectangle() {
        assert_eq!(rect_indices(2), vec![0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7]);
    }

    #[test]
    fn topology_values() {
        assert_eq!(host_topology(TRIANGLE_FAN).map(|t| t.as_raw()), Some(vk::PrimitiveTopology::TRIANGLE_FAN.as_raw()));
        assert_eq!(host_topology(QUAD_STRIP).map(|t| t.as_raw()), Some(vk::PrimitiveTopology::TRIANGLE_STRIP.as_raw()));
        assert_eq!(host_topology(RECT_LIST).map(|t| t.as_raw()), Some(vk::PrimitiveTopology::TRIANGLE_LIST.as_raw()));
        assert_eq!(host_topology(LINE_LOOP).map(|t| t.as_raw()), Some(vk::PrimitiveTopology::LINE_STRIP.as_raw()));
        assert!(host_topology(7).is_none());
        assert_eq!((rewrite_of(17), rewrite_of(18), rewrite_of(19), rewrite_of(6), rewrite_of(20), rewrite_of(4)), (Rewrite::Rects, Rewrite::Loop, Rewrite::Quads, Rewrite::None, Rewrite::None, Rewrite::None));
    }

    /// A rectangle of float2 positions and RGBA8 colours, top left, bottom left, bottom right: the fourth corner is the top right.
    #[test]
    fn rectangles_get_their_fourth_corner() {
        let vertex = |x: f32, y: f32, r: u8| {
            let mut v = Vec::new();
            v.extend(x.to_le_bytes());
            v.extend(y.to_le_bytes());
            v.extend([r, 0, 0, 255]);
            v
        };
        let src: Vec<u8> = [vertex(-1.0, 1.0, 0), vertex(-1.0, -1.0, 100), vertex(1.0, -1.0, 150)].concat();
        let mut dst = vec![0u8; 4 * 12];
        expand_rects(&src, &mut dst, 12, &[(0, 16), (8, 28)]);
        assert_eq!(dst[..36], src[..]);
        assert_eq!(dst[36..], vertex(1.0, 1.0, 50)[..]);
    }

    #[test]
    fn rectangles_complete_opposite_the_right_angle_in_every_order() {
        let [p, q, r] = [[0.0_f32, 0.0], [0.0, 1.0], [1.0, 0.0]];
        for (points, expected_corner, expected_fourth) in [
            ([p, q, r], 0, [1.0, 1.0]),
            ([p, r, q], 0, [1.0, 1.0]),
            ([q, p, r], 1, [1.0, 1.0]),
            ([r, p, q], 1, [1.0, 1.0]),
            ([q, r, p], 2, [1.0, 1.0]),
            ([r, q, p], 2, [1.0, 1.0]),
            ([p, [2.0, 0.0], r], 2, r),
        ] {
            let src: Vec<_> = points.into_iter().flatten().flat_map(f32::to_le_bytes).collect();
            let mut dst = [0; 32];
            expand_rects(&src, &mut dst, 8, &[(0, 16)]);
            assert_eq!(dst[..24], src);
            assert_eq!(dst[24..], expected_fourth.map(f32::to_le_bytes).concat());
            let corner = RectPosition::new(0, 16, 8).unwrap().corner(&src, 8);
            assert_eq!(corner, expected_corner);
            let indices = rect_indices_for(std::iter::once(corner));
            let points = [points[0], points[1], points[2], expected_fourth];
            let turn = |tri: &[u32]| {
                let [a, b, c] = [0, 1, 2].map(|i| points[tri[i] as usize]);
                (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
            };
            assert_eq!(turn(&indices[..3]), turn(&indices[3..]));
        }
    }

    #[test]
    fn halves_round_trip() {
        assert_eq!(f32_to_half(1.5), 0x3e00);
        assert_eq!(half_to_f32(0x3e00), 1.5);
        assert_eq!(half_to_f32(0xc000), -2.0);
        assert_eq!(f32_to_half(2.0 - 2f32.powi(-12)), 0x4000);
    }

    /// An element that reaches past the stride keeps the first vertex's bytes past the vertex.
    #[test]
    fn elements_past_the_stride_are_left_alone() {
        let vertex = |x: f32, y: f32| [x.to_le_bytes(), y.to_le_bytes()].concat();
        let src = [vertex(0.0, 2.0), vertex(0.0, 7.0), vertex(5.0, 7.0)].concat();
        let mut dst = vec![0u8; 4 * 8];
        expand_rects(&src, &mut dst, 8, &[(0, 16), (4, 2), (8, 28)]);
        assert_eq!(dst[..24], src[..]);
        assert_eq!(dst[24..], vertex(5.0, 2.0)[..]);
    }
}
