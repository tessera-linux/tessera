//! Full-subresource colour resolves between 2D images.

use super::Translator;
use crate::breakdown::{SegKind, switches};
use crate::objects::vk_format_for;
use ash::vk;
use std::sync::OnceLock;
use tessera_proto::calls::ResolveSubresource;
use tessera_proto::create::CreateResource;

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TESSERA_RESOLVE_SUBRESOURCE").is_none_or(|v| v != "0"))
}

fn color_format(format: u32) -> Option<vk::Format> {
    // The direct Vulkan resolve uses the format of the VkImage. Admit typed, normalized or
    // floating-point colour formats for which tessera has a Vulkan mapping.
    match format {
        2 | 6 | 10 | 11 | 13 | 16 | 24 | 26 | 28 | 29 | 31 | 34 | 35 | 37 | 41 | 49 | 51
        | 54 | 56 | 58 | 61 | 63 | 67 | 85 | 86 | 87 | 91 | 115 => vk_format_for(format, false),
        _ => None,
    }
}

fn subresource(desc: &CreateResource, index: u32) -> Option<(vk::ImageSubresourceLayers, vk::Extent3D)> {
    let width = u32::try_from(desc.width).ok()?;
    let height = desc.height;
    let mips = desc.mip_levels.max(1);
    if width == 0 || height == 0 || mips > u32::BITS - width.max(height).leading_zeros() {
        return None;
    }
    let mip = index % mips;
    let layer = index / mips;
    if layer >= desc.depth_or_array_size {
        return None;
    }
    let layers = vk::ImageSubresourceLayers::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .mip_level(mip)
        .base_array_layer(layer)
        .layer_count(1);
    let extent = vk::Extent3D { width: (width >> mip).max(1), height: (height >> mip).max(1), depth: 1 };
    Some((layers, extent))
}

pub(crate) fn plan(
    call: &ResolveSubresource,
    src: &CreateResource,
    dst: &CreateResource,
) -> Result<(vk::Format, vk::ImageResolve), &'static str> {
    // Resolve a multisampled source into a single-sample destination using the subresource
    // indices and format supplied by the call.
    if src.dimension != 3 || dst.dimension != 3 || call.src == call.dst || (src.flags | dst.flags) & 2 != 0 {
        return Err("resolve needs two distinct 2D colour images");
    }
    if !matches!(src.sample_count, 2 | 4 | 8) || src.mip_levels > 1 || dst.sample_count != 1 {
        return Err("resolve needs a multisampled source with one mip and a single-sample destination");
    }
    let format = color_format(call.format).ok_or("resolve format is outside the supported colour formats")?;
    let image_format = |r: &CreateResource| vk_format_for(r.format, false);
    if image_format(src) != Some(format) || image_format(dst) != Some(format) {
        return Err("resolve format does not match both image formats");
    }
    let (src_layers, src_extent) = subresource(src, call.src_subresource).ok_or("resolve source subresource is outside its image")?;
    let (dst_layers, dst_extent) = subresource(dst, call.dst_subresource).ok_or("resolve destination subresource is outside its image")?;
    if src_extent != dst_extent {
        return Err("resolve subresources have different extents");
    }
    let region = vk::ImageResolve::default().src_subresource(src_layers).dst_subresource(dst_layers).extent(src_extent);
    Ok((format, region))
}

impl Translator<'_> {
    pub(super) fn resolve_subresource(&mut self, call: &ResolveSubresource) {
        if !enabled() {
            self.not_translated("resolve is disabled by TESSERA_RESOLVE_SUBRESOURCE=0");
            return;
        }
        let objects = self.env.objects;
        let (Some(src_res), Some(dst_res)) = (objects.resource(call.src), objects.resource(call.dst)) else {
            self.not_translated("resolve names a resource that was not created");
            return;
        };
        let (format, region) = match plan(call, &src_res.desc, &dst_res.desc) {
            Ok(plan) => plan,
            Err(reason) => {
                self.not_translated(reason);
                return;
            }
        };
        if switches().copy {
            self.drop_call("debug skip (TESSERA_SKIP_PASS_KIND=copy)");
            return;
        }
        let gpu = &self.env.dev.gpu;
        // SAFETY: a format capability query on the live instance.
        let properties = unsafe { gpu.instance.get_physical_device_format_properties(gpu.physical, format) };
        let need = vk::FormatFeatureFlags::COLOR_ATTACHMENT | vk::FormatFeatureFlags::TRANSFER_SRC | vk::FormatFeatureFlags::TRANSFER_DST;
        if !properties.optimal_tiling_features.contains(need) {
            self.not_translated("resolve format lacks colour-attachment or transfer support");
            return;
        }
        let (Some(src), Some(dst)) = (self.image(call.src), self.image(call.dst)) else {
            self.not_translated("resolve could not make both images");
            return;
        };
        self.xfer_begin(SegKind::Copy);
        // Pending image transitions execute before the submission. The transfer barriers order
        // the resolve after earlier writes and before subsequent readers or writers.
        // SAFETY: both GENERAL images are live with transfer usage. `plan` verifies their region and format.
        unsafe {
            self.d().cmd_resolve_image(self.cb, src.image, vk::ImageLayout::GENERAL, dst.image, vk::ImageLayout::GENERAL, &[region]);
        }
        if !dst.drawn_to.replace(true) {
            self.drawn.push((call.dst, dst));
        }
        self.barrier_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_proto::calls::Call;
    use tessera_proto::pack::ArgWriter;
    use tessera_proto::{ObjectId, ObjectKind};

    fn synthetic_resolve() -> (ResolveSubresource, CreateResource, CreateResource) {
        let call = ResolveSubresource {
            dst: ObjectId::new(ObjectKind::Resource, 1).unwrap(),
            src: ObjectId::new(ObjectKind::Resource, 2).unwrap(),
            dst_subresource: 5,
            src_subresource: 3,
            format: 28,
        };
        let src = CreateResource {
            dimension: 3, width: 128, height: 64, depth_or_array_size: 4, mip_levels: 1,
            format: 28, sample_count: 4, sample_quality: 0, flags: 1, ..CreateResource::sample(0)
        };
        let dst = CreateResource {
            width: 256, height: 128, depth_or_array_size: 3, mip_levels: 2, sample_count: 1, ..src
        };
        (call, src, dst)
    }

    #[test]
    fn resolve_wire_keeps_distinct_source_and_destination_subresources() {
        // Both producers keep distinct indices and the explicit format.
        // recorder/victory-recorder.patch:406 and tessera-shim/src/list.rs:298.
        let (call, _, _) = synthetic_resolve();
        let pair = |low, high| u64::from(low) | (u64::from(high) << 32);
        let expected = [pair(call.dst.0, call.src.0), pair(5, 3), 28];
        assert_eq!(ResolveSubresource::decode(&expected), Some(call));
        assert_eq!(ResolveSubresource::decode(&expected[..2]), None);
        let mut words = [0; 3];
        let mut writer = ArgWriter::new(&mut words);
        call.encode(&mut writer).unwrap();
        assert_eq!(writer.finish(), expected.len());
        assert_eq!(words, expected);
    }

    #[test]
    fn resolve_region_uses_selected_mip_and_array_layers() {
        let (call, src, dst) = synthetic_resolve();
        let (format, region) = plan(&call, &src, &dst).unwrap();
        assert_eq!(format.as_raw(), vk::Format::R8G8B8A8_UNORM.as_raw());
        let layers = |s: vk::ImageSubresourceLayers| (s.aspect_mask.as_raw(), s.mip_level, s.base_array_layer, s.layer_count);
        let color = vk::ImageAspectFlags::COLOR.as_raw();
        assert_eq!(layers(region.src_subresource), (color, 0, 3, 1));
        assert_eq!(layers(region.dst_subresource), (color, 1, 2, 1));
        assert_eq!((region.extent.width, region.extent.height, region.extent.depth), (128, 64, 1));
    }

    #[test]
    fn resolve_refuses_incompatible_images_and_invalid_subresources() {
        let (call, src, dst) = synthetic_resolve();
        assert!(plan(&call, &CreateResource { sample_count: 1, ..src }, &dst).is_err());
        assert!(plan(&call, &src, &CreateResource { sample_count: 4, ..dst }).is_err());
        assert!(plan(&call, &src, &CreateResource { width: 128, ..dst }).is_err());
        assert!(plan(&call, &src, &CreateResource { format: 29, ..dst }).is_err());
        assert!(plan(&call, &src, &CreateResource { dimension: 4, ..dst }).is_err());
        assert!(plan(&call, &src, &CreateResource { flags: 2, ..dst }).is_err());
        assert!(plan(&ResolveSubresource { dst: call.src, ..call }, &src, &dst).is_err());
        assert!(plan(&ResolveSubresource { dst_subresource: 6, ..call }, &src, &dst).is_err());
        assert!(plan(&ResolveSubresource { src_subresource: 4, ..call }, &src, &dst).is_err());
        assert!(plan(&ResolveSubresource { format: 45, ..call }, &src, &dst).is_err());
    }
}
