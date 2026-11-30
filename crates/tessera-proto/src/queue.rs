//! Typed layouts of the queue-level records (opcodes `0x0100` to `0x01ff`).
//!
//! The header's object is the queue. Every record starts with a timestamp: nanoseconds since the
//! recording started, read from a monotonic clock when the call was made. A replay may report it and
//! must not depend on it.

use crate::calls::Call;
use crate::object::ObjectId;
use crate::pack::{ArgWriter, Items, Unpacker, Words32};
use crate::record::{Opcode, WriteError};

crate::item!(
    /// One plane of a present: the frame token the title gave it and its first resource (VIctory
    /// reads no other; `resource_count` says how many the plane lists).
    Plane, 2, { token: u64, resource: ObjectId, resource_count: u32 }
);

crate::item!(
    /// One plane of a retail `PresentX` uses the 72-byte console layout. It contains the
    /// prefix of [`Plane`] plus the parameters the console's display shows it with. `src` is the
    /// source view rectangle in pixels of the resource, `(left, top, right, bottom)`; `src_full` is 1
    /// when the title passed no rect array, which means the whole resource. `dest` is the destination
    /// placement base, `(left, top, right, bottom)`; `dest_full` is 1 when the title passed no base,
    /// which means full coverage of the display. `color_space` is the color space the title asked for,
    /// `scale_filter` is the upscale filter, and `flags` holds the present-plane flags. Zero flags
    /// indicate the default behaviour.
    ///
    /// One item takes nine words: the prefix of [`Plane`] (2), the source rectangle (2), the
    /// destination placement (2), two pairs of options (2) and the flags with padding (1).
    PlaneParams, 9, {
        token: u64,
        resource: ObjectId,
        resource_count: u32,
        src: [i32; 4],
        src_full: u32,
        dest: [f32; 4],
        dest_full: u32,
        color_space: u32,
        scale_filter: u32,
        flags: u32
    }
);

impl PlaneParams {
    /// The rectangle of the resource this plane shows, or `None` when the whole resource is shown: the
    /// title passed no rect array, or the rect it passed is empty or reversed.
    pub fn src_rect(&self) -> Option<[i32; 4]> {
        let [l, t, r, b] = self.src;
        (self.src_full == 0 && l < r && t < b).then_some(self.src)
    }

    /// The placement of this plane on the display, or `None` for full coverage: the title passed no
    /// base, or the base it passed is empty or reversed.
    pub fn dest_rect(&self) -> Option<[f32; 4]> {
        let [l, t, r, b] = self.dest;
        (self.dest_full == 0 && l < r && t < b).then_some(self.dest)
    }

    /// This plane as the older [`Plane`] record kept it.
    pub fn prefix(&self) -> Plane {
        Plane { token: self.token, resource: self.resource, resource_count: self.resource_count }
    }

    /// A plane of the older [`Present`] record: the prefix `p`, the whole resource as the source and
    /// full display coverage (that record kept no parameters).
    pub fn from_prefix(p: Plane) -> PlaneParams {
        PlaneParams {
            token: p.token,
            resource: p.resource,
            resource_count: p.resource_count,
            src: [0; 4],
            src_full: 1,
            dest: [0.0; 4],
            dest_full: 1,
            color_space: 0,
            scale_filter: 0,
            flags: 0,
        }
    }
}

crate::item!(
    /// One run of a `CopyPageMappingsBatchX` call, with its destination worked out: `address` is where
    /// the run starts. `kind` 0 maps `count` pool pages from `start` on, 1 maps pool page `start`
    /// at each of `count` pages, 2 unmaps `count` pages, 3 leaves them.
    PageRangeEntry, 3, { address: u64, kind: u32, start: u32, count: u32 }
);

/// `ExecuteCommandLists` and `ExecuteCommandLists2X`: the recordings the queue runs, in order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Execute<'a> {
    /// Nanoseconds since the recording started.
    pub timestamp: u64,
    /// The frame token of the `2X` form, else 0.
    pub token: u64,
    /// The flags of the `2X` form, else 0.
    pub flags: u32,
    /// The recording ids (see `docs/trace-format.md`, section 6) of the lists.
    pub recordings: Words32<'a>,
}

impl<'a> Call<'a> for Execute<'a> {
    const OPCODE: Opcode = Opcode::Execute;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u64(self.timestamp)?;
        w.u64(self.token)?;
        w.u32(self.flags)?;
        w.u32(self.recordings.len() as u32)?;
        self.recordings.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let timestamp = r.u64()?;
        let token = r.u64()?;
        let flags = r.u32()?;
        let n = r.u32()? as usize;
        let recordings = Words32::read(&mut r, n)?;
        r.finish()?;
        Some(Execute { timestamp, token, flags, recordings })
    }
}

/// `PresentX`: ends a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Present<'a> {
    /// Nanoseconds since the recording started.
    pub timestamp: u64,
    /// The planes.
    pub planes: Items<'a, Plane>,
}

impl<'a> Call<'a> for Present<'a> {
    const OPCODE: Opcode = Opcode::Present;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u64(self.timestamp)?;
        w.u32(self.planes.len() as u32)?;
        self.planes.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let timestamp = r.u64()?;
        let n = r.u32()? as usize;
        let planes = Items::read(&mut r, n)?;
        r.finish()?;
        Some(Present { timestamp, planes })
    }
    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        self.planes.visit(f);
    }
}

/// `PresentX` with the retail plane parameters: ends a frame, one [`PlaneParams`] per plane. The shim
/// writes this when it can read the console's 72-byte plane layout; [`Present`] is the older form and
/// stays decodable for recordings that predate it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentPlanes<'a> {
    /// Nanoseconds since the recording started.
    pub timestamp: u64,
    /// The planes.
    pub planes: Items<'a, PlaneParams>,
}

impl<'a> Call<'a> for PresentPlanes<'a> {
    const OPCODE: Opcode = Opcode::PresentPlanes;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u64(self.timestamp)?;
        w.u32(self.planes.len() as u32)?;
        self.planes.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let timestamp = r.u64()?;
        let n = r.u32()? as usize;
        let planes = Items::read(&mut r, n)?;
        r.finish()?;
        Some(PresentPlanes { timestamp, planes })
    }
    fn objects(&self, f: &mut dyn FnMut(ObjectId)) {
        self.planes.visit(f);
    }
}

crate::fixed_calls! {
    /// `Signal` and `Signal2X`: the queue sets the fence when the work before it is done.
    Signal = Signal { timestamp: u64, fence: ObjectId, value: u64 }
    /// `Wait`: the queue holds what comes next until the fence reaches the value.
    Wait = Wait { timestamp: u64, fence: ObjectId, value: u64 }
}

/// `CopyPageMappingsBatchX` as the title passed it. Informational: the replayer applies the `MapAlias`
/// records the call caused, which carry resolved addresses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CopyPageMappings<'a> {
    /// Nanoseconds since the recording started.
    pub timestamp: u64,
    /// The title address the source pool is mapped at.
    pub pool: u64,
    /// The pool's size in pages.
    pub pool_pages: u32,
    /// The call's flags.
    pub flags: u32,
    /// The runs, with their destinations.
    pub ranges: Items<'a, PageRangeEntry>,
}

impl<'a> Call<'a> for CopyPageMappings<'a> {
    const OPCODE: Opcode = Opcode::CopyPageMappings;
    fn encode(&self, w: &mut ArgWriter<'_>) -> Result<(), WriteError> {
        w.u64(self.timestamp)?;
        w.u64(self.pool)?;
        w.u32(self.pool_pages)?;
        w.u32(self.flags)?;
        w.u64(self.ranges.len() as u64)?;
        self.ranges.put_all(w)
    }
    fn decode(args: &'a [u64]) -> Option<Self> {
        let mut r = Unpacker::new(args);
        let timestamp = r.u64()?;
        let pool = r.u64()?;
        let pool_pages = r.u32()?;
        let flags = r.u32()?;
        let n = usize::try_from(r.u64()?).ok()?;
        let ranges = Items::read(&mut r, n)?;
        r.finish()?;
        Some(CopyPageMappings { timestamp, pool, pool_pages, flags, ranges })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::ObjectKind;
    use crate::pack::Item;

    #[test]
    fn queue_records_round_trip() {
        let mut buf = [0u64; 64];
        let ids = [3u32, 4, 5];
        let e = Execute { timestamp: 99, token: 7, flags: 1, recordings: Words32::Typed(&ids) };
        let mut w = ArgWriter::new(&mut buf);
        e.encode(&mut w).unwrap();
        let n = w.finish();
        assert_eq!(n, 2 + 1 + 2);
        assert_eq!(Execute::decode(&buf[..n]), Some(e));
        assert_eq!(Execute::decode(&buf[..n - 1]), None);

        let planes = [Plane { token: 5, resource: ObjectId::new(ObjectKind::Resource, 1).unwrap(), resource_count: 1 }];
        let p = Present { timestamp: 1, planes: Items::Typed(&planes) };
        let mut w = ArgWriter::new(&mut buf);
        p.encode(&mut w).unwrap();
        let n = w.finish();
        assert_eq!(Present::decode(&buf[..n]), Some(p));

        let s = Signal::sample(3);
        let mut w = ArgWriter::new(&mut buf);
        s.encode(&mut w).unwrap();
        let n = w.finish();
        assert_eq!(Signal::decode(&buf[..n]), Some(s));
        assert_eq!(Wait::decode(&buf[..n]).map(|w| w.value), Some(s.value));

        let ranges = [PageRangeEntry { address: 0x1_0000_0000, kind: 0, start: 4, count: 8 }];
        let c = CopyPageMappings { timestamp: 2, pool: 0x2_0000_0000, pool_pages: 100, flags: 0, ranges: Items::Typed(&ranges) };
        let mut w = ArgWriter::new(&mut buf);
        c.encode(&mut w).unwrap();
        let n = w.finish();
        assert_eq!(CopyPageMappings::decode(&buf[..n]), Some(c));
    }

    fn params(resource: u32) -> PlaneParams {
        PlaneParams {
            token: 5,
            resource: ObjectId::new(ObjectKind::Resource, resource).unwrap(),
            resource_count: 2,
            src: [0, 0, 1920, 1080],
            src_full: 0,
            dest: [0.0, 0.0, 1.0, 1.0],
            dest_full: 0,
            color_space: 0,
            scale_filter: 1,
            flags: 0,
        }
    }

    #[test]
    fn retail_planes_round_trip() {
        let mut buf = [0u64; 64];
        let planes = [params(1), params(2)];
        let p = PresentPlanes { timestamp: 7, planes: Items::Typed(&planes) };
        let mut w = ArgWriter::new(&mut buf);
        p.encode(&mut w).unwrap();
        let n = w.finish();
        // The timestamp and the padded count, then two planes of nine words.
        assert_eq!(n, 2 + 2 * PlaneParams::WORDS);
        assert_eq!(PresentPlanes::decode(&buf[..n]), Some(p));
        // A record cut short does not decode.
        assert_eq!(PresentPlanes::decode(&buf[..n - 1]), None);
    }

    #[test]
    fn the_older_present_record_maps_to_whole_resource_planes() {
        let p = Plane { token: 9, resource: ObjectId::new(ObjectKind::Resource, 3).unwrap(), resource_count: 4 };
        let got = PlaneParams::from_prefix(p);
        assert_eq!(got.prefix(), p);
        assert_eq!((got.src_rect(), got.dest_rect()), (None, None));
        assert_eq!((got.color_space, got.scale_filter, got.flags), (0, 0, 0));
    }

    #[test]
    fn full_and_degenerate_plane_geometry_mean_whole_resource() {
        let mut p = params(1);
        assert_eq!(p.src_rect(), Some([0, 0, 1920, 1080]));
        assert_eq!(p.dest_rect(), Some([0.0, 0.0, 1.0, 1.0]));
        p.src_full = 1;
        assert_eq!(p.src_rect(), None);
        p.src_full = 0;
        // Empty and reversed rectangles show the whole resource.
        p.src = [5, 5, 5, 9];
        assert_eq!(p.src_rect(), None);
        p.src = [9, 9, 5, 5];
        assert_eq!(p.src_rect(), None);
        p.dest_full = 1;
        assert_eq!(p.dest_rect(), None);
        p.dest_full = 0;
        p.dest = [1.0, 0.0, 1.0, 1.0];
        assert_eq!(p.dest_rect(), None);
    }
}
