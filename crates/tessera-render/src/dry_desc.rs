//! What each descriptor of a heap would become on the host, decided without a device: the CPU half of
//! `descriptors.rs` `write_descriptor` (record decoding, resource lookup, buffer ranges against mapped
//! memory, texture format and layout). Every reason string here is the one `descriptors.rs` or
//! `textures.rs` gives, so counts from the dry run and `descriptor kinds written / not written` of a real
//! run can be laid side by side.

use crate::dry_mem::{Mem, RangeClass};
use crate::objects::{Objects, vk_format, vk_format_for};
use std::collections::HashMap;
use tessera_proto::ObjectId;
use tessera_proto::create::CreateResource;
use tessera_proto::pack::Words32;
use tessera_proto::views::{DefineShape, PlacedView, ViewRecord, view_kind};
use victory_formats::texture::{Desc, Dimension, Layout, format};

/// A `DefineView` entry.
#[derive(Clone, Debug)]
pub(crate) struct ViewInfo {
    pub generation: u32,
    pub kind: u32,
    pub resource: ObjectId,
    pub desc: Vec<u32>,
    pub has_desc: bool,
}

/// The trace's objects, as far as descriptors need them.
#[derive(Default)]
pub(crate) struct Objs {
    pub resources: HashMap<ObjectId, CreateResource>,
    pub views: Vec<Option<ViewInfo>>,
    pub shapes: HashMap<u32, DefineShape>,
}

impl Objs {
    pub(crate) fn define_view(&mut self, index: u32, v: ViewInfo) {
        let i = index as usize;
        if self.views.len() <= i {
            self.views.resize(i + 1, None);
        }
        self.views[i] = Some(v);
    }

    pub(crate) fn view(&self, index: u32, generation: u32) -> Option<&ViewInfo> {
        self.views.get(index as usize)?.as_ref().filter(|v| v.generation == generation)
    }
}

/// The outcome for one slot.
#[derive(Default)]
pub(crate) struct Verdict {
    /// What the slot becomes when it works ("buffer SRV raw", ...), empty when it does not.
    pub kind: String,
    /// Why no host descriptor is written.
    pub problem: Option<String>,
    /// Where the memory of a buffer range lies.
    pub mem: Option<RangeClass>,
    /// A texture the slot names, once per texture: key, whether the conversion path accepts it, its memory.
    pub texture: Option<TextureInfo>,
    /// The title range of a buffer unordered access view (the GPU may write it).
    pub uav: Option<(u64, u64)>,
    /// The title range a buffer view of any kind covers.
    pub range: Option<(u64, u64)>,
    /// What the slot names: a resource or a placed view.
    pub ident: Option<Ident>,
    /// The resource record of that (for a placed view, the one its description words make).
    pub res: Option<CreateResource>,
    /// The view is an unordered access view.
    pub unordered: bool,
}

/// What a view slot names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Ident {
    /// A resource object of the trace.
    Res(ObjectId),
    /// A view of placed memory: shape number and address.
    Placed(PlacedSource, u64),
}

/// The trace definition behind a placed view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum PlacedSource {
    Shape(u32),
    Entry(u32, u32),
}

pub(crate) struct TextureInfo {
    pub key: (u64, u32, u64, u32, u32, u32),
    /// "converted" or the reason `textures.rs` gives for not converting.
    pub conversion: String,
    pub mem: RangeClass,
    pub format: u32,
    pub bytes: u64,
    /// Bytes the host image takes (converted texels, or the render target's size).
    pub host_bytes: u64,
    /// A render or depth target.
    pub is_target: bool,
}

fn bad(why: impl Into<String>) -> Verdict {
    Verdict { problem: Some(why.into()), ..Default::default() }
}

fn ok(kind: &str) -> Verdict {
    Verdict { kind: kind.into(), ..Default::default() }
}

/// Decides what the 12 bytes of a slot become. `sampler` is true for a slot of a sampler heap.
pub(crate) fn classify(o: &Objs, mem: &Mem, words: [u32; 3], sampler: bool) -> Verdict {
    let Some(rec) = ViewRecord::decode(words) else {
        return if words == [0; 3] { ok("empty slot (zero words)") } else { bad("slot holds bytes that are not a view record") };
    };
    if sampler {
        let ViewRecord::Entry { index, generation } = rec else { return bad("sampler slot holds a view of memory") };
        let Some(v) = o.view(index, generation) else { return bad("sampler entry is missing or stale") };
        return match v.kind {
            view_kind::CONSOLE_SAMPLER if v.desc.len() >= 21 => ok("sampler (console description)"),
            view_kind::CONSOLE_SAMPLER => bad("console sampler with fewer than 21 words"),
            view_kind::SAMPLER if v.desc.len() >= 13 => ok("sampler (host description)"),
            view_kind::SAMPLER => bad("sampler with fewer than 13 words"),
            k => bad(format!("a sampler heap slot holds a view of kind {k}")),
        };
    }
    match rec {
        ViewRecord::Constant { address, size } => constant(mem, address, u64::from(size)),
        ViewRecord::Entry { index, generation } => {
            let Some(v) = o.view(index, generation) else { return bad("view table entry is missing or stale") };
            match v.kind {
                view_kind::CONSTANT => {
                    if v.desc.len() < 3 {
                        return bad("constant view without its three words");
                    }
                    constant(mem, u64::from(v.desc[0]) | u64::from(v.desc[1]) << 32, u64::from(v.desc[2]))
                }
                view_kind::SHADER | view_kind::UNORDERED => {
                    let unordered = v.kind == view_kind::UNORDERED;
                    if v.resource.is_null() {
                        return bad(format!("a view with no resource (dimension word {})", v.desc.get(1).copied().unwrap_or(0)));
                    }
                    let Some(res) = o.resources.get(&v.resource) else { return bad("the view names a resource the trace never created") };
                    let mut w = [0u32; 10];
                    let mut out = if res.dimension == 1 {
                        if v.has_desc && v.desc.len() >= 10 {
                            w.copy_from_slice(&v.desc[..10]);
                        } else {
                            w[1] = 1;
                            w[8] = 1;
                        }
                        if w[1] == 0 {
                            w[1] = 1;
                        }
                        buffer_view(mem, unordered, &w, res.address, res.width)
                    } else {
                        if v.has_desc && v.desc.len() >= 10 {
                            w.copy_from_slice(&v.desc[..10]);
                        }
                        texture(mem, res, unordered, &w)
                    };
                    out.ident = Some(Ident::Res(v.resource));
                    out.res = Some(*res);
                    out.unordered = unordered;
                    out
                }
                view_kind::PLACED if crate::descriptors::indexed_placed_enabled() => {
                    let Some(view) = v.has_desc.then(|| PlacedView::decode(Words32::Typed(&v.desc))).flatten() else {
                        return bad("invalid indexed placed view payload");
                    };
                    placed(mem, PlacedSource::Entry(index, generation), view)
                }
                view_kind::SAMPLER | view_kind::CONSOLE_SAMPLER => bad("a sampler in a view heap"),
                k => bad(format!("view kind {k}")),
            }
        }
        ViewRecord::Placed { shape, address } => {
            let Some(s) = o.shapes.get(&shape) else { return bad("placed view names a shape the trace did not define") };
            placed(mem, PlacedSource::Shape(shape), PlacedView::from_shape(s, address))
        }
    }
}

fn placed(mem: &Mem, source: PlacedSource, view: PlacedView) -> Verdict {
    let address = view.address();
    let resource = Objects::placed_desc(address, &view.resource);
    let mut verdict = if resource.dimension == 1 {
        buffer_view(mem, view.unordered, view.prefix(), address, resource.width)
    } else {
        texture(mem, &resource, view.unordered, view.prefix())
    };
    verdict.ident = Some(Ident::Placed(source, address));
    verdict.res = Some(resource);
    verdict.unordered = view.unordered;
    verdict
}

fn buffer_range(mem: &Mem, kind: &str, address: u64, range: u64) -> Verdict {
    if range == 0 {
        return bad("buffer view of zero bytes");
    }
    let class = mem.range(address, range);
    if class == RangeClass::Outside {
        return Verdict { problem: Some("buffer view outside the title's mapped range".into()), mem: Some(class), range: Some((address, range)), ..Default::default() };
    }
    let uav = kind.contains("UAV").then_some((address, range));
    Verdict { kind: kind.into(), mem: Some(class), uav, range: Some((address, range)), ..Default::default() }
}

fn constant(mem: &Mem, address: u64, size: u64) -> Verdict {
    buffer_range(mem, "constant buffer view", address, size.min(65536 * 16))
}

fn buffer_view(mem: &Mem, unordered: bool, w: &[u32; 10], base: u64, len: u64) -> Verdict {
    let (first, num, stride, flags, dim) = if unordered { (u64::from(w[2]) | u64::from(w[3]) << 32, u64::from(w[4]), w[5], w[8], w[1]) } else { (u64::from(w[4]) | u64::from(w[5]) << 32, u64::from(w[6]), w[7], w[8], w[1]) };
    if dim != 1 {
        return bad(format!("a buffer's view with dimension word {dim}"));
    }
    let raw = flags & 1 != 0;
    let fmt = vk_format(w[0]);
    let typed = stride == 0 && !raw;
    let elem = if stride > 0 {
        u64::from(stride)
    } else if raw {
        4
    } else {
        match fmt {
            Some(f) => u64::from(crate::descriptors::typed_element_bytes(f)),
            None => return bad(format!("typed buffer view of format {}", w[0])),
        }
    };
    let offset = first.saturating_mul(elem);
    if offset >= len.max(1) && len > 0 {
        return bad("buffer view starts past the end of its resource");
    }
    let range = if num == 0 { len.saturating_sub(offset) } else { (num * elem).min(len.saturating_sub(offset)) };
    let kind = match (unordered, typed, raw) {
        (false, true, _) => "buffer SRV typed",
        (false, false, true) => "buffer SRV raw",
        (false, false, false) => "buffer SRV structured",
        (true, true, _) => "buffer UAV typed",
        (true, false, true) => "buffer UAV raw",
        (true, false, false) => "buffer UAV structured",
    };
    buffer_range(mem, kind, base + offset, range)
}

fn texture(mem: &Mem, c: &CreateResource, unordered: bool, w: &[u32; 10]) -> Verdict {
    if !matches!(c.dimension, 2..=4) {
        return bad(format!("resource dimension {} is not a texture", c.dimension));
    }
    let depth_use = c.flags & 2 != 0;
    let Some(vkf) = vk_format_for(c.format, depth_use) else { return bad(format!("format {} has no Vulkan equivalent here", c.format)) };
    let is_depth = crate::objects::is_depth_format(vkf);
    let (mips, layers, depth3) = texture_shape(c);
    let dim = w[1];
    let (base_mip, base_layer) = if unordered {
        match dim {
            0 | 2 | 4 | 8 => (w[2], 0),
            3 | 5 => (w[2], w[3]),
            d => return bad(format!("unordered access view of dimension {d}")),
        }
    } else {
        match dim {
            0 => (0, 0),
            2 | 4 | 8 | 9 => (w[4], 0),
            3 | 5 | 10 => (w[4], w[6]),
            d => return bad(format!("shader view of dimension {d} (multisampled or acceleration structure)")),
        }
    };
    if is_depth && unordered {
        // With TESSERA_DEPTH_TWIN=1 the live and card paths redirect this UAV to a storage twin (depth_twin.rs).
        if let Some((plane, _)) = crate::depth_twin::uav_target(c, w) {
            return Verdict { kind: crate::depth_twin::dry_kind(plane).into(), ..Default::default() };
        }
        if crate::depth_twin::enabled() {
            // Split the refusals by what the twin rule looks at, so the tally names the formats it misses.
            return bad(format!(
                "unordered access view of a depth image (no twin: format {} dimension {} flags {:#x} samples {})",
                c.format, c.dimension, c.flags, c.sample_count
            ));
        }
        return bad("unordered access view of a depth image");
    }
    if base_mip >= mips || base_layer >= layers.max(1) {
        return bad("view starts past the image's mips or slices");
    }
    let kind = match (unordered, is_depth) {
        (false, false) => "texture SRV",
        (false, true) => "texture SRV (depth)",
        (true, _) => "texture UAV",
    };
    // The conversion path (`textures.rs` `queue` and `convert`), once per texture.
    let key = (c.address, c.format, c.width, c.height, c.depth_or_array_size | mips << 16, c.layout);
    let is_target = is_depth || c.flags & 3 != 0;
    let host_bytes = if is_target { crate::reach::target_bytes(c, vkf) } else { crate::reach::host_bytes(c).unwrap_or(0) };
    let (conversion, bytes, class) = if is_target {
        ("render or depth target: drawn, not loaded".to_string(), 0, RangeClass::Data)
    } else {
        match convert_check(c, mips, layers, depth3) {
            Ok(size) => ("converted".to_string(), size, mem.range(c.address, size.max(1))),
            Err(e) => (e, 0, RangeClass::Data),
        }
    };
    Verdict { kind: kind.into(), texture: Some(TextureInfo { key, conversion, mem: class, format: c.format, bytes, host_bytes, is_target }), ..Default::default() }
}

fn texture_shape(c: &CreateResource) -> (u32, u32, u32) {
    let layers = if c.dimension == 4 { 1 } else { c.depth_or_array_size.max(1) };
    let depth3 = if c.dimension == 4 { c.depth_or_array_size.max(1) } else { 1 };
    let max_mips = 64 - c.width.max(u64::from(c.height)).max(u64::from(depth3)).leading_zeros();
    (c.mip_levels.clamp(1, max_mips.max(1)), layers, depth3)
}

/// The recorded footprint of a texture, or its console layout size for views without one.
pub(crate) fn title_texture_bytes(c: &CreateResource) -> Option<u64> {
    if c.size != 0 {
        return Some(c.size);
    }
    let (mips, layers, depth3) = texture_shape(c);
    convert_check(c, mips, layers, depth3).ok()
}

fn convert_check(c: &CreateResource, mips: u32, layers: u32, depth3: u32) -> Result<u64, String> {
    let f = format(c.format).ok_or_else(|| format!("format {} has no console layout here", c.format))?;
    let swizzle = crate::textures::swizzle_of(c.layout)?;
    if c.sample_count > 1 {
        return Err("multisampled".into());
    }
    let (dimension, third) = match c.dimension {
        2 => (Dimension::Tex1d, layers),
        4 => (Dimension::Tex3d, depth3),
        _ => (Dimension::Tex2d, layers),
    };
    let lay = Layout::new(&Desc { dimension, width: c.width as u32, height: c.height.max(1), depth: third, mips, element_bytes: f.bytes, block: f.block, samples: 1, swizzle }).map_err(|e| format!("layout {e:?}"))?;
    if !lay.addressable() {
        return Err("the swizzle mode has no addressing here".into());
    }
    Ok(lay.size)
}

/// Whether `textures.rs` could convert the memory of this resource if it were loaded, as text ("yes" or the reason).
pub(crate) fn convert_ok(c: &CreateResource) -> String {
    if !matches!(c.dimension, 2..=4) {
        return "not a texture".into();
    }
    let (mips, layers, depth3) = texture_shape(c);
    match convert_check(c, mips, layers, depth3) {
        Ok(_) => "yes".into(),
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A constant buffer view held whole in its record and the same view as a table entry decide the same way.
    #[test]
    fn a_constant_record_and_the_equal_table_entry_classify_alike() {
        let mem = Mem::new(0x1000, 0x10_0000);
        let mut objs = Objs::default();
        let (address, size) = (0x2000u64, 256u32);
        objs.define_view(7, ViewInfo { generation: 1, kind: view_kind::CONSTANT, resource: ObjectId::NULL, desc: vec![address as u32, (address >> 32) as u32, size], has_desc: true });
        let table = ViewRecord::Entry { index: 7, generation: 1 }.encode().unwrap();
        let whole = ViewRecord::Constant { address, size }.encode().unwrap();
        for (address, size) in [(address, size), (0x20_0000_0000u64, 64)] {
            objs.define_view(7, ViewInfo { generation: 1, kind: view_kind::CONSTANT, resource: ObjectId::NULL, desc: vec![address as u32, (address >> 32) as u32, size], has_desc: true });
            let whole = if address == 0x2000 { whole } else { ViewRecord::Constant { address, size }.encode().unwrap() };
            let (a, b) = (classify(&objs, &mem, table, false), classify(&objs, &mem, whole, false));
            assert_eq!((a.kind, a.problem, a.mem, a.range, a.uav), (b.kind, b.problem, b.mem, b.range, b.uav));
        }
    }
}
