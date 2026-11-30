//! Two presented planes as one image: the console's display rule, as applied in an earlier private VIctory tree
//! (`crates/victory-gpu/src/compose.rs`, from the codec-d/cool_fox fork).
//! The second plane (the interface) goes over the first (the scene), each scaled to the display, and
//! the overlay is premultiplied: `o.rgb + s.rgb * (1 - o.a)`. Each plane is sampled inside its source
//! view rectangle, the console's `PresentX` plane parameter ([`tessera_proto::queue::PlaneParams`]).
//!
//! The pass is ours: a fullscreen triangle (`shaders/present_planes.vert`) and a fragment shader that
//! samples both planes (`shaders/present_planes.frag`, the words in `compose_spirv_frag.rs` and
//! `compose_spirv_vert.rs`). The composite is an image of ours, in the scene plane's format, that
//! [`crate::present::Presenter::present_image`] shows as any presented image. One plane with a source
//! rectangle and no overlay is cropped by a plain blit; the shader pass runs only for two planes.
//!
//! Destination placements are recorded and logged. Composition uses full coverage, which is the
//! default for a null destination base. [`uv_window`]
//! documents the rectangle rule.
//!
//! `TESSERA_PRESENT_SECOND_PLANE=0` turns the composition off: the first plane is shown alone, as
//! before this module existed. `TESSERA_PRESENT_PLANE_GEOMETRY=0` turns the source rectangles off:
//! every plane is sampled whole.

use ash::vk;
use std::collections::HashMap;
use std::sync::Arc;
use tessera_pool::Gpu as PoolGpu;

use crate::device::RenderDevice;

/// Whether a second presented plane is composed over the first (`TESSERA_PRESENT_SECOND_PLANE`).
pub fn second_plane_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_PRESENT_SECOND_PLANE").is_none_or(|v| v != "0"))
}

/// Whether the planes' source view rectangles are applied (`TESSERA_PRESENT_PLANE_GEOMETRY`).
pub fn geometry_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_PRESENT_PLANE_GEOMETRY").is_none_or(|v| v != "0"))
}

/// The uv window of a source view rectangle `rect` in an image of `size`: `(offset, scale)` over the
/// normalized uv, so that the window covers the rectangle's part of the image. `None` gives the whole
/// image; a rectangle outside the image is clamped to it. The caller has already rejected empty and
/// reversed rectangles ([`tessera_proto::queue::PlaneParams::src_rect`]).
pub fn uv_window(rect: Option<[i32; 4]>, size: (u32, u32)) -> ([f32; 2], [f32; 2]) {
    let Some([l, t, r, b]) = rect else { return ([0.0, 0.0], [1.0, 1.0]) };
    let (w, h) = (size.0.max(1) as i32, size.1.max(1) as i32);
    let l = l.clamp(0, w);
    let t = t.clamp(0, h);
    let r = r.clamp(l, w);
    let b = b.clamp(t, h);
    let f = |v: i32| v as f32;
    ([f(l) / f(w), f(t) / f(h)], [f(r - l) / f(w), f(b - t) / f(h)])
}

/// One sampled plane of the compose: the image, a view of all of it, its size and format.
#[derive(Clone, Copy)]
pub struct PlaneSrc {
    /// The image, in the general layout; its writers have been waited for.
    pub image: vk::Image,
    /// A view of the whole image.
    pub view: vk::ImageView,
    /// The image's size.
    pub size: (u32, u32),
    /// The image's format.
    pub format: vk::Format,
    /// Samples per texel.
    pub samples: u32,
}

impl PlaneSrc {
    /// A presented image of the engine as one sampled plane.
    pub fn of_image(img: &crate::objects::ImageObj, dev: &RenderDevice) -> Result<PlaneSrc, String> {
        Ok(PlaneSrc { image: img.image, view: img.full_view(dev)?, size: (img.width, img.height), format: img.format, samples: img.samples })
    }
}

/// The composite one compose or crop produced. The image is the composer's own and stays valid until
/// its next composite (both are waited for) or its drop; `present_image` copies it before returning.
#[derive(Clone, Copy)]
pub struct Composite {
    /// The image, in the general layout.
    pub image: vk::Image,
    /// Its size.
    pub size: (u32, u32),
    /// Its format.
    pub format: vk::Format,
}

/// The composite image the composer reuses.
struct Target {
    image: vk::Image,
    view: vk::ImageView,
    memory: vk::DeviceMemory,
    size: (u32, u32),
    format: vk::Format,
    /// Whether the image has been moved out of `UNDEFINED` already.
    used: bool,
}

/// The two-plane compose pass and its composite image. One per engine; made on first use.
pub struct Composer {
    gpu: Arc<PoolGpu>,
    sampler: vk::Sampler,
    set_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    layout: vk::PipelineLayout,
    /// One pipeline per composite format (the rendering info names it).
    pipelines: HashMap<vk::Format, vk::Pipeline>,
    target: Option<Target>,
}

impl Composer {
    /// Makes the sampler, the descriptor pool and the layout. The pipelines are made per format on
    /// first use.
    pub fn new(dev: &RenderDevice) -> Result<Composer, String> {
        let d = dev.dev();
        // SAFETY: every object below is created here and destroyed in `Drop`; submissions run through
        // `one_shot_waiting`, which locks the queue and waits.
        unsafe {
            let sampler = d
                .create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(vk::Filter::LINEAR)
                        .min_filter(vk::Filter::LINEAR)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                    None,
                )
                .map_err(|e| format!("compose: vkCreateSampler: {e}"))?;
            let binding = |binding: u32| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(binding)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            };
            let set_layout = d
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&[binding(0), binding(1)]),
                    None,
                )
                .map_err(|e| format!("compose: vkCreateDescriptorSetLayout: {e}"))?;
            let pool = d
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                        .max_sets(4)
                        .pool_sizes(&[vk::DescriptorPoolSize::default().ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).descriptor_count(8)]),
                    None,
                )
                .map_err(|e| format!("compose: vkCreateDescriptorPool: {e}"))?;
            let push = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::FRAGMENT).offset(0).size(32)];
            let layout = d
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&[set_layout]).push_constant_ranges(&push),
                    None,
                )
                .map_err(|e| format!("compose: vkCreatePipelineLayout: {e}"))?;
            Ok(Composer { gpu: dev.gpu.clone(), sampler, set_layout, pool, layout, pipelines: HashMap::new(), target: None })
        }
    }

    /// Composes `overlay` over `scene`, each sampled inside its source view rectangle (`None` for the
    /// whole plane), into a composite of the scene's format and the size the scene's rectangle names
    /// (the scene's own size when it has none). Both planes are scaled to the composite.
    pub fn compose(
        &mut self,
        dev: &RenderDevice,
        scene: &PlaneSrc,
        overlay: &PlaneSrc,
        scene_rect: Option<[i32; 4]>,
        overlay_rect: Option<[i32; 4]>,
    ) -> Result<Composite, String> {
        for (name, plane) in [("scene", scene), ("overlay", overlay)] {
            if plane.samples != 1 {
                return Err(format!("compose: the {name} plane has {} samples", plane.samples));
            }
            if !sampled_linear_ok(&self.gpu, plane.format) {
                return Err(format!("compose: the {name} plane's format {} cannot be sampled linearly", crate::objects::format_label(plane.format)));
            }
        }
        let size = match scene_rect {
            Some([l, t, r, b]) => ((r - l).max(1) as u32, (b - t).max(1) as u32),
            None => scene.size,
        };
        let (s_off, s_scale) = uv_window(scene_rect, scene.size);
        let (o_off, o_scale) = uv_window(overlay_rect, overlay.size);
        let pipeline = self.pipeline(dev, scene.format)?;
        self.target(dev, size, scene.format)?;
        let (target_image, target_view, first_use) = {
            let t = self.target.as_mut().expect("made above");
            (t.image, t.view, !t.used)
        };
        let d = dev.dev();
        let set = {
            // SAFETY: the pool is ours; the set is freed after the submission has waited.
            unsafe {
                let set = d
                    .allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(self.pool).set_layouts(&[self.set_layout]))
                    .map_err(|e| format!("compose: vkAllocateDescriptorSets: {e}"))?[0];
                let infos = [
                    vk::DescriptorImageInfo::default().sampler(self.sampler).image_view(scene.view).image_layout(vk::ImageLayout::GENERAL),
                    vk::DescriptorImageInfo::default().sampler(self.sampler).image_view(overlay.view).image_layout(vk::ImageLayout::GENERAL),
                ];
                let writes = [
                    vk::WriteDescriptorSet::default().dst_set(set).dst_binding(0).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&infos[..1]),
                    vk::WriteDescriptorSet::default().dst_set(set).dst_binding(1).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&infos[1..]),
                ];
                d.update_descriptor_sets(&writes, &[]);
                set
            }
        };
        let mut push = [0u8; 32];
        for (k, f) in [s_off[0], s_off[1], s_scale[0], s_scale[1], o_off[0], o_off[1], o_scale[0], o_scale[1]].into_iter().enumerate() {
            push[4 * k..4 * k + 4].copy_from_slice(&f.to_le_bytes());
        }
        let layout = self.layout;
        let r = self
            .gpu
            .one_shot_waiting(&[], |d, cb| {
                // SAFETY: recording on a command buffer of ours; every handle is live and the queue
                // is locked by `one_shot_waiting`.
                unsafe {
                    let mb = [
                        vk::MemoryBarrier2::default()
                            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                            .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                            .dst_access_mask(vk::AccessFlags2::SHADER_READ),
                    ];
                    let ib = if first_use {
                        vec![image_barrier(target_image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL)]
                    } else {
                        vec![]
                    };
                    d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb).image_memory_barriers(&ib));
                    d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::GRAPHICS, layout, 0, &[set], &[]);
                    d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pipeline);
                    d.cmd_push_constants(cb, layout, vk::ShaderStageFlags::FRAGMENT, 0, &push);
                    d.cmd_set_viewport(cb, 0, &[vk::Viewport::default().x(0.0).y(0.0).width(size.0 as f32).height(size.1 as f32).min_depth(0.0).max_depth(1.0)]);
                    d.cmd_set_scissor(cb, 0, &[vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: size.0, height: size.1 } }]);
                    // A full-screen triangle covers every pixel, so the previous contents are not read.
                    let attachment = [vk::RenderingAttachmentInfo::default().image_view(target_view).image_layout(vk::ImageLayout::GENERAL).load_op(vk::AttachmentLoadOp::DONT_CARE).store_op(vk::AttachmentStoreOp::STORE)];
                    let rendering = vk::RenderingInfo::default().render_area(vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: size.0, height: size.1 } }).layer_count(1).color_attachments(&attachment);
                    d.cmd_begin_rendering(cb, &rendering);
                    d.cmd_draw(cb, 3, 1, 0, 0);
                    d.cmd_end_rendering(cb);
                }
            })
            .map_err(|e| format!("compose: the pass did not run: {e}"));
        // SAFETY: the submission above was waited for; the set is no longer in use.
        let _ = unsafe { d.free_descriptor_sets(self.pool, &[set]) };
        r?;
        if let Some(t) = self.target.as_mut() {
            t.used = true;
        }
        Ok(Composite { image: target_image, size, format: scene.format })
    }

    /// Crops `scene` to `rect` by a blit, for one plane without an overlay. The composite has the
    /// rectangle's size and the scene's format.
    pub fn crop(&mut self, dev: &RenderDevice, scene: &PlaneSrc, rect: [i32; 4]) -> Result<Composite, String> {
        let [l, t, r, b] = rect;
        let size = ((r - l).max(1) as u32, (b - t).max(1) as u32);
        self.target(dev, size, scene.format)?;
        let (target_image, first_use) = {
            let t = self.target.as_mut().expect("made above");
            (t.image, !t.used)
        };
        let region = vk::ImageBlit::default()
            .src_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .src_offsets([vk::Offset3D { x: l, y: t, z: 0 }, vk::Offset3D { x: r, y: b, z: 0 }])
            .dst_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .dst_offsets([vk::Offset3D::default(), vk::Offset3D { x: size.0 as i32, y: size.1 as i32, z: 0 }]);
        let src = scene.image;
        self.gpu
            .one_shot_waiting(&[], |d, cb| {
                // SAFETY: recording; both images are live and in the general layout.
                unsafe {
                    let mb = [
                        vk::MemoryBarrier2::default()
                            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                            .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                            .dst_access_mask(vk::AccessFlags2::TRANSFER_READ),
                    ];
                    let ib = if first_use {
                        vec![image_barrier(target_image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL)]
                    } else {
                        vec![]
                    };
                    d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb).image_memory_barriers(&ib));
                    d.cmd_blit_image(cb, src, vk::ImageLayout::GENERAL, target_image, vk::ImageLayout::GENERAL, &[region], vk::Filter::LINEAR);
                }
            })
            .map_err(|e| format!("crop: the blit did not run: {e}"))?;
        if let Some(t) = self.target.as_mut() {
            t.used = true;
        }
        Ok(Composite { image: target_image, size, format: scene.format })
    }

    /// The pipeline for a composite of `format`, made on first use (the rendering info names the
    /// format; the viewport and scissor are dynamic).
    fn pipeline(&mut self, dev: &RenderDevice, format: vk::Format) -> Result<vk::Pipeline, String> {
        if let Some(&p) = self.pipelines.get(&format) {
            return Ok(p);
        }
        let blend = vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA);
        let pipeline = compose_pipeline(dev.dev(), format, self.layout, &crate::compose_spirv_frag::WORDS, blend)?;
        self.pipelines.insert(format, pipeline);
        Ok(pipeline)
    }

    /// Makes the composite image unless it already has this `size` and `format`.
    fn target(&mut self, dev: &RenderDevice, size: (u32, u32), format: vk::Format) -> Result<(), String> {
        if self.target.as_ref().is_some_and(|t| t.size == size && t.format == format) {
            return Ok(());
        }
        self.drop_target(dev.dev());
        let (image, memory, view) = make_2d(&self.gpu, dev.dev(), size, format, vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC)?;
        self.target = Some(Target { image, view, memory, size, format, used: false });
        Ok(())
    }

    fn drop_target(&mut self, d: &ash::Device) {
        // SAFETY: every submission that used the target was waited for (`one_shot_waiting`).
        if let Some(t) = self.target.take() {
            unsafe {
                d.destroy_image_view(t.view, None);
                d.destroy_image(t.image, None);
                d.free_memory(t.memory, None);
            }
        }
    }
}

impl Drop for Composer {
    fn drop(&mut self) {
        // SAFETY: the renderer waits for every submission before it drops this.
        unsafe {
            let d = &self.gpu.device;
            for p in self.pipelines.values() {
                d.destroy_pipeline(*p, None);
            }
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_pool(self.pool, None);
            d.destroy_descriptor_set_layout(self.set_layout, None);
            d.destroy_sampler(self.sampler, None);
            if let Some(t) = self.target.take() {
                d.destroy_image_view(t.view, None);
                d.destroy_image(t.image, None);
                d.free_memory(t.memory, None);
            }
        }
    }
}

/// The fullscreen-triangle pipeline, shared by the scene compose and the HUD overlay.
fn compose_pipeline(
    d: &ash::Device,
    format: vk::Format,
    layout: vk::PipelineLayout,
    fragment: &[u32],
    blend_attachment: vk::PipelineColorBlendAttachmentState,
) -> Result<vk::Pipeline, String> {
    let vert = vk::ShaderModuleCreateInfo::default().code(&crate::compose_spirv_vert::WORDS);
    let frag = vk::ShaderModuleCreateInfo::default().code(fragment);
    // SAFETY: the modules are destroyed below; the pipeline is destroyed in `Drop`.
    unsafe {
        let vert = d.create_shader_module(&vert, None).map_err(|e| format!("compose: vkCreateShaderModule (vert): {e}"))?;
        let frag = match d.create_shader_module(&frag, None) {
            Ok(m) => m,
            Err(e) => {
                d.destroy_shader_module(vert, None);
                return Err(format!("compose: vkCreateShaderModule (frag): {e}"));
            }
        };
        let name = c"main";
        let stages = [
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vert).name(name),
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(frag).name(name),
        ];
        let vi = vk::PipelineVertexInputStateCreateInfo::default();
        let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let rs = vk::PipelineRasterizationStateCreateInfo::default().cull_mode(vk::CullModeFlags::NONE).front_face(vk::FrontFace::COUNTER_CLOCKWISE).line_width(1.0);
        let msaa = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blend_attachments = [blend_attachment];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
        let formats = [format];
        let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vi)
            .input_assembly_state(&ia)
            .viewport_state(&vp)
            .rasterization_state(&rs)
            .multisample_state(&msaa)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout)
            .push_next(&mut rendering);
        let r = match d.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None) {
            Ok(ps) => Ok(ps[0]),
            Err((pipelines, e)) => {
                for pipeline in pipelines {
                    d.destroy_pipeline(pipeline, None);
                }
                Err(format!("compose: vkCreateGraphicsPipelines: {e}"))
            }
        };
        d.destroy_shader_module(vert, None);
        d.destroy_shader_module(frag, None);
        r
    }
}

/// A 2D single-sample colour image of `size` and `format` in device-local memory, with a view of all
/// of it, in the `UNDEFINED` layout. Used for the composite, HUD texture and test planes.
fn make_2d(gpu: &PoolGpu, d: &ash::Device, size: (u32, u32), format: vk::Format, usage: vk::ImageUsageFlags) -> Result<(vk::Image, vk::DeviceMemory, vk::ImageView), String> {
    // SAFETY: the image, memory and view are created and bound to each other here; the caller
    // destroys them after every submission that used them was waited for.
    unsafe {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width: size.0.max(1), height: size.1.max(1), depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = d.create_image(&info, None).map_err(|e| format!("compose: vkCreateImage: {e}"))?;
        let req = d.get_image_memory_requirements(image);
        let ty = gpu
            .find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::empty())
            .ok_or("compose: no device local memory type")?;
        let memory = d
            .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None)
            .map_err(|e| {
                d.destroy_image(image, None);
                format!("compose: vkAllocateMemory: {e}")
            })?;
        if let Err(e) = d.bind_image_memory(image, memory, 0) {
            d.destroy_image(image, None);
            d.free_memory(memory, None);
            return Err(format!("compose: vkBindImageMemory: {e}"));
        }
        let view = d
            .create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1)),
                None,
            )
            .map_err(|e| {
                d.destroy_image(image, None);
                d.free_memory(memory, None);
                format!("compose: vkCreateImageView: {e}")
            })?;
        Ok((image, memory, view))
    }
}

/// A layout barrier for the composite image into the general layout.
fn image_barrier(image: vk::Image, old: vk::ImageLayout, new: vk::ImageLayout) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
        .src_access_mask(vk::AccessFlags2::empty())
        .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT | vk::PipelineStageFlags2::TRANSFER)
        .dst_access_mask(vk::AccessFlags2::SHADER_WRITE | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE | vk::AccessFlags2::TRANSFER_WRITE)
        .old_layout(old)
        .new_layout(new)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1))
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
}

/// True when an image of `format` can be sampled with a linear filter.
fn sampled_linear_ok(gpu: &PoolGpu, format: vk::Format) -> bool {
    // SAFETY: a plain query on the live instance.
    let p = unsafe { gpu.instance.get_physical_device_format_properties(gpu.physical, format) };
    p.optimal_tiling_features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR)
}

// The window overlay uses the compose vertex shader and preserves the sampled premultiplied alpha.
// Fragment source (GLSL 450, glslc -O --target-env=vulkan1.3):
// layout(location=0) in vec2 uv;
// layout(location=0) out vec4 color;
// layout(set=0, binding=0) uniform sampler2D pixels;
// void main() { color = texture(pixels, uv); }
#[cfg(feature = "window")]
const HUD_FRAGMENT: &[u32] = &[
    0x07230203, 0x00010600, 0x000d000b, 0x00000014, 0x00000000, 0x00020011, 0x00000001, 0x0006000b,
    0x00000001, 0x4c534c47, 0x6474732e, 0x3035342e, 0x00000000, 0x0003000e, 0x00000000, 0x00000001,
    0x0008000f, 0x00000004, 0x00000004, 0x6e69616d, 0x00000000, 0x00000009, 0x0000000d, 0x00000011,
    0x00030010, 0x00000004, 0x00000007, 0x00040047, 0x00000009, 0x0000001e, 0x00000000, 0x00040047,
    0x0000000d, 0x00000021, 0x00000000, 0x00040047, 0x0000000d, 0x00000022, 0x00000000, 0x00040047,
    0x00000011, 0x0000001e, 0x00000000, 0x00020013, 0x00000002, 0x00030021, 0x00000003, 0x00000002,
    0x00030016, 0x00000006, 0x00000020, 0x00040017, 0x00000007, 0x00000006, 0x00000004, 0x00040020,
    0x00000008, 0x00000003, 0x00000007, 0x0004003b, 0x00000008, 0x00000009, 0x00000003, 0x00090019,
    0x0000000a, 0x00000006, 0x00000001, 0x00000000, 0x00000000, 0x00000000, 0x00000001, 0x00000000,
    0x0003001b, 0x0000000b, 0x0000000a, 0x00040020, 0x0000000c, 0x00000000, 0x0000000b, 0x0004003b,
    0x0000000c, 0x0000000d, 0x00000000, 0x00040017, 0x0000000f, 0x00000006, 0x00000002, 0x00040020,
    0x00000010, 0x00000001, 0x0000000f, 0x0004003b, 0x00000010, 0x00000011, 0x00000001, 0x00050036,
    0x00000002, 0x00000004, 0x00000000, 0x00000003, 0x000200f8, 0x00000005, 0x0004003d, 0x0000000b,
    0x0000000e, 0x0000000d, 0x0004003d, 0x0000000f, 0x00000012, 0x00000011, 0x00050057, 0x00000007,
    0x00000013, 0x0000000e, 0x00000012, 0x0003003e, 0x00000009, 0x00000013, 0x000100fd, 0x00010038,
];

#[cfg(feature = "window")]
pub(crate) use window_overlay::HudOverlay;

#[cfg(feature = "window")]
mod window_overlay {
    use super::*;
    use crate::present::hud::Bitmap;
    use tessera_pool::HostBuffer;

    const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

    struct Texture {
        image: vk::Image,
        memory: vk::DeviceMemory,
        view: vk::ImageView,
        upload: HostBuffer,
        bitmap: Arc<Bitmap>,
        // While a fresh bitmap is pending, used tells which layout to transition from.
        used: bool,
        pending: bool,
    }

    /// The overlay plane is drawn on the window thread in its normal blit/present command buffer.
    pub(crate) struct HudOverlay {
        gpu: Arc<PoolGpu>,
        format: vk::Format,
        sampler: vk::Sampler,
        set_layout: vk::DescriptorSetLayout,
        pool: vk::DescriptorPool,
        set: vk::DescriptorSet,
        layout: vk::PipelineLayout,
        pipeline: vk::Pipeline,
        views: HashMap<vk::Image, vk::ImageView>,
        texture: Option<Texture>,
    }

    impl HudOverlay {
        pub(crate) fn new(gpu: Arc<PoolGpu>, format: vk::Format) -> Result<Self, String> {
            let mut overlay = Self {
                gpu, format, sampler: vk::Sampler::null(), set_layout: vk::DescriptorSetLayout::null(),
                pool: vk::DescriptorPool::null(), set: vk::DescriptorSet::null(),
                layout: vk::PipelineLayout::null(), pipeline: vk::Pipeline::null(),
                views: HashMap::new(), texture: None,
            };
            let d = &overlay.gpu.device;
            // SAFETY: this object owns the handles as soon as they are created. Drop unwinds partial setup.
            unsafe {
                let features = overlay.gpu.instance.get_physical_device_format_properties(overlay.gpu.physical, format);
                if !features.optimal_tiling_features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND) {
                    return Err(format!("swapchain format {} cannot blend the HUD", format.as_raw()));
                }
                let create = vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR).min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE);
                overlay.sampler = d.create_sampler(&create, None).map_err(|e| e.to_string())?;
                let binding = [vk::DescriptorSetLayoutBinding::default()
                    .binding(0).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1).stage_flags(vk::ShaderStageFlags::FRAGMENT)];
                overlay.set_layout = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&binding), None)
                    .map_err(|e| e.to_string())?;
                let sizes = [vk::DescriptorPoolSize::default().ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).descriptor_count(1)];
                overlay.pool = d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes), None)
                    .map_err(|e| e.to_string())?;
                let layouts = [overlay.set_layout];
                overlay.set = d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(overlay.pool).set_layouts(&layouts))
                    .map_err(|e| e.to_string())?[0];
                overlay.layout = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts), None)
                    .map_err(|e| e.to_string())?;
            }
            let blend = vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .color_write_mask(vk::ColorComponentFlags::RGBA);
            overlay.pipeline = compose_pipeline(d, format, overlay.layout, HUD_FRAGMENT, blend)?;
            Ok(overlay)
        }

        /// Called after the previous window submission has finished.
        pub(crate) fn prepare(&mut self, dst: vk::Image, bitmap: Arc<Bitmap>) -> Result<vk::ImageView, String> {
            let d = &self.gpu.device;
            let view = match self.views.entry(dst) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let create = vk::ImageViewCreateInfo::default().image(dst).format(self.format)
                        .view_type(vk::ImageViewType::TYPE_2D).subresource_range(range());
                    // SAFETY: a view of the current swapchain image. The chain drops views before the swapchain.
                    *entry.insert(unsafe { d.create_image_view(&create, None) }.map_err(|e| e.to_string())?)
                }
            };
            if let Some(texture) = &mut self.texture
                && (texture.bitmap.width, texture.bitmap.height) == (bitmap.width, bitmap.height)
            {
                if !Arc::ptr_eq(&texture.bitmap, &bitmap) {
                    texture.upload.bytes_mut().copy_from_slice(&bitmap.pixels);
                    texture.bitmap = bitmap;
                    texture.pending = true;
                }
                return Ok(view);
            }
            let mut upload = HostBuffer::new(&self.gpu, bitmap.pixels.len()).map_err(|e| e.to_string())?;
            upload.bytes_mut().copy_from_slice(&bitmap.pixels);
            let (image, memory, sampled_view) = make_2d(&self.gpu, d, (bitmap.width, bitmap.height), FORMAT,
                vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)?;
            let info = [vk::DescriptorImageInfo::default().sampler(self.sampler).image_view(sampled_view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let writes = [vk::WriteDescriptorSet::default().dst_set(self.set)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&info)];
            // SAFETY: the set is only used by the previous window submission, whose fence was waited.
            unsafe { d.update_descriptor_sets(&writes, &[]) };
            self.drop_texture();
            self.texture = Some(Texture { image, memory, view: sampled_view, upload, bitmap, used: false, pending: true });
            Ok(view)
        }

        /// Records the HUD upload if needed and blends the plane over the already blitted scene.
        pub(crate) fn draw(&mut self, cmd: vk::CommandBuffer, view: vk::ImageView, rect: vk::Rect2D) {
            let d = &self.gpu.device;
            let texture = self.texture.as_mut().expect("prepared overlay");
            if texture.pending {
                texture.record_upload(d, cmd);
            }
            let attachment = [vk::RenderingAttachmentInfo::default()
                .image_view(view).image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::LOAD).store_op(vk::AttachmentStoreOp::STORE)];
            let rendering = vk::RenderingInfo::default().render_area(rect).layer_count(1).color_attachments(&attachment);
            // The compose vertex shader maps uv.y=0 to clip.y=+1. The negative viewport keeps row
            // zero of the CPU bitmap at the top of the window.
            let bottom = rect.offset.y as f32 + rect.extent.height as f32;
            let viewport = [vk::Viewport::default().x(rect.offset.x as f32).y(bottom)
                .width(rect.extent.width as f32).height(-(rect.extent.height as f32)).max_depth(1.0)];
            // SAFETY: recording on the window command buffer, with a live color attachment and sampled image.
            unsafe {
                d.cmd_begin_rendering(cmd, &rendering);
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
                d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, self.layout, 0, &[self.set], &[]);
                d.cmd_set_viewport(cmd, 0, &viewport);
                d.cmd_set_scissor(cmd, 0, &[rect]);
                d.cmd_draw(cmd, 3, 1, 0, 0);
                d.cmd_end_rendering(cmd);
            }
        }

        pub(crate) fn clear_views(&mut self) {
            // SAFETY: the chain waits for the queue before releasing or replacing the swapchain.
            for (_, view) in self.views.drain() {
                unsafe { self.gpu.device.destroy_image_view(view, None) };
            }
        }

        fn drop_texture(&mut self) {
            if let Some(texture) = self.texture.take() {
                let d = &self.gpu.device;
                // SAFETY: the window fence or queue was waited for.
                unsafe {
                    d.destroy_image_view(texture.view, None);
                    d.destroy_image(texture.image, None);
                    d.free_memory(texture.memory, None);
                }
            }
        }
    }

    impl Texture {
        fn record_upload(&mut self, d: &ash::Device, cmd: vk::CommandBuffer) {
            let transfer = (vk::PipelineStageFlags2::TRANSFER, vk::AccessFlags2::TRANSFER_WRITE, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            let sampled = (vk::PipelineStageFlags2::FRAGMENT_SHADER, vk::AccessFlags2::SHADER_SAMPLED_READ, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            let initial = (vk::PipelineStageFlags2::NONE, vk::AccessFlags2::NONE, vk::ImageLayout::UNDEFINED);
            let barrier = |(src_stage, src_access, old), (dst_stage, dst_access, new)| {
                vk::ImageMemoryBarrier2::default().image(self.image).subresource_range(range())
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED).dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .old_layout(old).new_layout(new).src_stage_mask(src_stage).src_access_mask(src_access)
                    .dst_stage_mask(dst_stage).dst_access_mask(dst_access)
            };
            let to_copy = [barrier(if self.used { sampled } else { initial }, transfer)];
            let to_sample = [barrier(transfer, sampled)];
            let extent = vk::Extent3D { width: self.bitmap.width, height: self.bitmap.height, depth: 1 };
            let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
            let region = [vk::BufferImageCopy::default().image_subresource(layers).image_extent(extent)];
            // SAFETY: the coherent staging buffer was written before submit. The barriers describe the texture's uses.
            unsafe {
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&to_copy));
                d.cmd_copy_buffer_to_image(cmd, self.upload.buffer, self.image, transfer.2, &region);
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&to_sample));
            }
            self.used = true;
            self.pending = false;
        }
    }

    impl Drop for HudOverlay {
        fn drop(&mut self) {
            self.clear_views();
            self.drop_texture();
            let d = &self.gpu.device;
            // SAFETY: every window submission has finished. A partial constructor leaves null handles.
            unsafe {
                d.destroy_pipeline(self.pipeline, None);
                d.destroy_pipeline_layout(self.layout, None);
                d.destroy_descriptor_pool(self.pool, None);
                d.destroy_descriptor_set_layout(self.set_layout, None);
                d.destroy_sampler(self.sampler, None);
            }
        }
    }

    fn range() -> vk::ImageSubresourceRange {
        vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_rectangle_names_its_part_of_the_uv_space() {
        assert_eq!(uv_window(None, (1920, 1080)), ([0.0, 0.0], [1.0, 1.0]));
        assert_eq!(uv_window(Some([0, 0, 1920, 1080]), (1920, 1080)), ([0.0, 0.0], [1.0, 1.0]));
        // The right-bottom quadrant.
        assert_eq!(uv_window(Some([960, 540, 1920, 1080]), (1920, 1080)), ([0.5, 0.5], [0.5, 0.5]));
        // A rectangle outside the image is clamped to it.
        assert_eq!(uv_window(Some([-960, -540, 2880, 1620]), (1920, 1080)), ([0.0, 0.0], [1.0, 1.0]));
        // An odd rectangle keeps its own share.
        assert_eq!(
            uv_window(Some([160, 90, 1120, 630]), (1920, 1080)),
            ([160.0 / 1920.0, 90.0 / 1080.0], [960.0 / 1920.0, 540.0 / 1080.0])
        );
    }

    #[test]
    fn the_shader_is_the_fork_compose_with_two_windows() {
        let frag = include_str!("../shaders/present_planes.frag");
        // The overlay blend of the old tree's compose (a premultiplied overlay over the attenuated scene).
        assert!(frag.contains("clamp(o.rgb + s.rgb * (1.0 - clamp(o.a, 0.0, 1.0)), 0.0, 1.0)"), "the blend rule changed");
        // Both planes have their own uv window from the push constants.
        assert!(frag.contains("pc.scene_window.xy + v_uv * pc.scene_window.zw") && frag.contains("pc.over_window.xy + v_uv * pc.over_window.zw"));
        assert!(frag.contains("binding = 0) uniform sampler2D scene") && frag.contains("binding = 1) uniform sampler2D over"));
        let vert = include_str!("../shaders/present_planes.vert");
        assert!(vert.contains("gl_VertexIndex") && vert.contains("vec4(v_uv * vec2(2.0, -2.0) + vec2(-1.0, 1.0), 0.0, 1.0)"));
    }
}

/// Card tests of the compose pass (each skips itself without a device). They mirror the old tree's
/// compose test: a base at one resolution, an overlay at another with transparent, half-opaque green
/// and opaque blue pixels, and the composite read back as RGBA8.
#[cfg(test)]
mod device_tests {
    use super::*;
    use crate::device::{RenderDevice, create_shared_gpu};

    /// An RGBA8 plane `w` by `h`, `pixels` filling it row by row.
    struct Plane {
        src: PlaneSrc,
        memory: vk::DeviceMemory,
    }

    /// The bytes of a `[f32; 4]` colour as RGBA8.
    fn rgba(c: [f32; 4]) -> [u8; 4] {
        let mut out = [0u8; 4];
        for (k, v) in c.iter().enumerate() {
            out[k] = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        out
    }

    /// A device with the compose's own images: a staging image is filled with `pixels` and copied.
    fn plane(gpu: &PoolGpu, d: &ash::Device, size: (u32, u32), pixels: &[[u8; 4]]) -> Result<Plane, String> {
        let (image, memory, view) = make_2d(gpu, d, size, vk::Format::R8G8B8A8_UNORM, vk::ImageUsageFlags::TRANSFER_DST)?;
        let (staging, staging_memory) = {
            // SAFETY: a host-visible linear image of the same extent, filled through its mapped
            // memory and destroyed after the copy has been waited for.
            unsafe {
                let info = vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .extent(vk::Extent3D { width: size.0, height: size.1, depth: 1 })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::LINEAR)
                    .usage(vk::ImageUsageFlags::TRANSFER_SRC)
                    .initial_layout(vk::ImageLayout::PREINITIALIZED);
                let staging = d.create_image(&info, None).map_err(|e| format!("compose test: vkCreateImage (staging): {e}"))?;
                let req = d.get_image_memory_requirements(staging);
                let ty = gpu
                    .find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT, vk::MemoryPropertyFlags::empty())
                    .ok_or("compose test: no host visible memory type")?;
                let staging_memory = d
                    .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None)
                    .map_err(|e| format!("compose test: vkAllocateMemory (staging): {e}"))?;
                d.bind_image_memory(staging, staging_memory, 0).map_err(|e| format!("compose test: vkBindImageMemory (staging): {e}"))?;
                let layout = d.get_image_subresource_layout(staging, vk::ImageSubresource::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(0).array_layer(0));
                let at = d
                    .map_memory(staging_memory, 0, req.size, vk::MemoryMapFlags::empty())
                    .map_err(|e| format!("compose test: vkMapMemory: {e}"))?
                    .cast::<u8>()
                    .add(layout.offset as usize);
                for (y, row) in pixels.chunks(size.0 as usize).enumerate() {
                    let dst = at.add(y * layout.row_pitch as usize).cast::<[u8; 4]>();
                    // `row` is `size.0` pixels of 4 bytes, `dst` has a row's room.
                    std::ptr::copy_nonoverlapping(row.as_ptr(), dst, row.len());
                }
                d.unmap_memory(staging_memory);
                (staging, staging_memory)
            }
        };
        let region = vk::ImageCopy::default()
            .src_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .dst_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .extent(vk::Extent3D { width: size.0, height: size.1, depth: 1 });
        gpu.one_shot(|d, cb| {
            // SAFETY: recording; both images are live, the staging image is preinitialized.
            unsafe {
                let barrier = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::HOST)
                    .src_access_mask(vk::AccessFlags2::HOST_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .old_layout(vk::ImageLayout::PREINITIALIZED)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .image(staging)
                    .subresource_range(vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1))
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)];
                d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().image_memory_barriers(&barrier));
                d.cmd_copy_image(cb, staging, vk::ImageLayout::GENERAL, image, vk::ImageLayout::GENERAL, &[region]);
            }
        })
        .map_err(|e| format!("compose test: the fill did not run: {e}"))?;
        // SAFETY: the copy above was waited for.
        unsafe {
            d.destroy_image(staging, None);
            d.free_memory(staging_memory, None);
        }
        Ok(Plane { src: PlaneSrc { image, view, size, format: vk::Format::R8G8B8A8_UNORM, samples: 1 }, memory })
    }

    /// Reads a 1-pixel RGBA8 composite back as its four bytes.
    fn read_first_pixel(gpu: &PoolGpu, d: &ash::Device, c: Composite) -> Result<[u8; 4], String> {
        // SAFETY: a host buffer of ours, mapped while read, destroyed after the copy was waited for.
        unsafe {
            let info = vk::BufferCreateInfo::default().size(4).usage(vk::BufferUsageFlags::TRANSFER_DST);
            let buf = d.create_buffer(&info, None).map_err(|e| format!("compose test: vkCreateBuffer: {e}"))?;
            let req = d.get_buffer_memory_requirements(buf);
            let ty = gpu
                .find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT, vk::MemoryPropertyFlags::empty())
                .ok_or("compose test: no host visible memory type")?;
            let memory = d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None).map_err(|e| format!("compose test: vkAllocateMemory: {e}"))?;
            d.bind_buffer_memory(buf, memory, 0).map_err(|e| format!("compose test: vkBindBufferMemory: {e}"))?;
            let region = vk::BufferImageCopy::default().image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1)).image_extent(vk::Extent3D { width: 1, height: 1, depth: 1 });
            gpu.one_shot(|d, cb| {
                d.cmd_copy_image_to_buffer(cb, c.image, vk::ImageLayout::GENERAL, buf, &[region]);
            })
            .map_err(|e| format!("compose test: the readback did not run: {e}"))?;
            let at = d.map_memory(memory, 0, 4, vk::MemoryMapFlags::empty()).map_err(|e| format!("compose test: vkMapMemory: {e}"))?.cast::<u8>();
            let out = [*at.add(0), *at.add(1), *at.add(2), *at.add(3)];
            d.unmap_memory(memory);
            d.destroy_buffer(buf, None);
            d.free_memory(memory, None);
            Ok(out)
        }
    }

    fn clean_up(d: &ash::Device, p: Plane) {
        // SAFETY: the copies that used the plane were waited for.
        unsafe {
            d.destroy_image_view(p.src.view, None);
            d.destroy_image(p.src.image, None);
            d.free_memory(p.memory, None);
        }
    }

    #[test]
    fn composes_a_premultiplied_overlay_over_a_scaled_base() {
        let gpu = match create_shared_gpu() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("SKIP composes_a_premultiplied_overlay_over_a_scaled_base: {e}");
                return;
            }
        };
        let rd = RenderDevice::new(gpu.clone());
        let d = rd.dev();
        // A half-red base at 1x1. The overlay at 3x1 holds a transparent, a half-opaque green and an
        // opaque blue pixel (the old tree's compose test data).
        let base_pixels = [rgba([0.5, 0.0, 0.0, 1.0])];
        let over_pixels = [rgba([0.0, 0.0, 0.0, 0.0]), rgba([0.0, 0.5, 0.0, 0.5]), rgba([0.0, 0.0, 1.0, 1.0])];
        let base = plane(&gpu, d, (1, 1), &base_pixels).unwrap();
        let over = plane(&gpu, d, (3, 1), &over_pixels).unwrap();
        let mut composer = Composer::new(&rd).unwrap();
        // The overlay's right-most pixel, windowed to the whole composite.
        let c = composer.compose(&rd, &base.src, &over.src, None, Some([2, 0, 3, 1])).unwrap();
        assert_eq!((c.size, c.format.as_raw()), ((1, 1), vk::Format::R8G8B8A8_UNORM.as_raw()));
        let got = read_first_pixel(&gpu, d, c).unwrap();
        assert_eq!(got, [0, 0, 255, 255], "the opaque blue covers the base");
        // The overlay's middle pixel: premultiplied half green over the half-red base.
        let c = composer.compose(&rd, &base.src, &over.src, None, Some([1, 0, 2, 1])).unwrap();
        let got = read_first_pixel(&gpu, d, c).unwrap();
        assert_eq!(got, [64, 128, 0, 255], "half green over half red");
        // The overlay's transparent pixel leaves the base alone.
        let c = composer.compose(&rd, &base.src, &over.src, None, Some([0, 0, 1, 1])).unwrap();
        let got = read_first_pixel(&gpu, d, c).unwrap();
        assert_eq!(got, [128, 0, 0, 255], "a transparent overlay shows the base");
        clean_up(d, base);
        clean_up(d, over);
    }

    #[test]
    fn a_lone_plane_is_cropped_to_its_rectangle() {
        let gpu = match create_shared_gpu() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("SKIP a_lone_plane_is_cropped_to_its_rectangle: {e}");
                return;
            }
        };
        let rd = RenderDevice::new(gpu.clone());
        let d = rd.dev();
        // Two pixels: dark red, bright red.
        let pixels = [rgba([0.25, 0.0, 0.0, 1.0]), rgba([0.75, 0.0, 0.0, 1.0])];
        let base = plane(&gpu, d, (2, 1), &pixels).unwrap();
        let mut composer = Composer::new(&rd).unwrap();
        let c = composer.crop(&rd, &base.src, [1, 0, 2, 1]).unwrap();
        assert_eq!(c.size, (1, 1));
        let got = read_first_pixel(&gpu, d, c).unwrap();
        assert_eq!(got, [191, 0, 0, 255], "the crop keeps the right pixel");
        clean_up(d, base);
    }
}
