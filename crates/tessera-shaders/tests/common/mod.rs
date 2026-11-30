//! A small offscreen Vulkan harness for the shader tests and the pipeline coverage example.
//!
//! Everything here is test code; it takes the shortest path to "the driver accepts it and the result is
//! right". There is no validation layer on this machine, so nothing here proves conformance to the Vulkan
//! specification.
#![allow(dead_code)]

pub mod programs;
pub mod trivial_vs;

use std::ffi::{CStr, c_char};

use ash::vk;
use tessera_shaders::Layout;

/// Heap descriptor types a mutable binding may hold, in the order of `VkMutableDescriptorTypeListEXT`.
const MUTABLE_TYPES: [vk::DescriptorType; 6] = [
    vk::DescriptorType::SAMPLED_IMAGE,
    vk::DescriptorType::STORAGE_IMAGE,
    vk::DescriptorType::UNIFORM_TEXEL_BUFFER,
    vk::DescriptorType::STORAGE_TEXEL_BUFFER,
    vk::DescriptorType::UNIFORM_BUFFER,
    vk::DescriptorType::STORAGE_BUFFER,
];

/// The device and the extension function tables the tests use.
pub struct Gpu {
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    pub phys: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue: vk::Queue,
    pub family: u32,
    pub db: ash::ext::descriptor_buffer::Device,
    pub mem_props: vk::PhysicalDeviceMemoryProperties,
    pub db_props: vk::PhysicalDeviceDescriptorBufferPropertiesEXT<'static>,
    pub name: String,
    pub extensions: Vec<String>,
    pub has_mesh: bool,
}

impl Gpu {
    /// Creates a device with every feature the driver reports that the converted shaders may need, or says
    /// why not.
    pub fn new() -> Result<Gpu, String> {
        // SAFETY: loading the Vulkan loader library; ash resolves its entry points.
        let entry = unsafe { ash::Entry::load() }.map_err(|e| format!("no Vulkan loader: {e}"))?;
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let ici = vk::InstanceCreateInfo::default().application_info(&app);
        // SAFETY: `ici` and what it points at live through the call.
        let instance = unsafe { entry.create_instance(&ici, None) }.map_err(|e| format!("instance: {e}"))?;
        // SAFETY: the instance is live.
        let phys_devices = unsafe { instance.enumerate_physical_devices() }.map_err(|e| e.to_string())?;
        let phys = phys_devices
            .iter()
            .copied()
            // SAFETY: `p` came from this instance.
            .max_by_key(|&p| match unsafe { instance.get_physical_device_properties(p) }.device_type {
                vk::PhysicalDeviceType::DISCRETE_GPU => 2,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
                _ => 0,
            })
            .ok_or("no physical device")?;
        // SAFETY: `phys` is a live handle of this instance.
        let props = unsafe { instance.get_physical_device_properties(phys) };
        // SAFETY: as above; the name is a NUL-terminated array.
        let name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }.to_string_lossy().into_owned();
        // SAFETY: as above.
        let ext_props = unsafe { instance.enumerate_device_extension_properties(phys) }.map_err(|e| e.to_string())?;
        let extensions: Vec<String> = ext_props
            .iter()
            // SAFETY: extension names are NUL-terminated arrays.
            .map(|e| unsafe { CStr::from_ptr(e.extension_name.as_ptr()) }.to_string_lossy().into_owned())
            .collect();
        let has = |n: &CStr| extensions.iter().any(|e| e.as_bytes() == n.to_bytes());
        for need in [ash::ext::descriptor_buffer::NAME, ash::ext::mutable_descriptor_type::NAME] {
            if !has(need) {
                return Err(format!("{} lacks {}", name, need.to_string_lossy()));
            }
        }
        let mut wanted: Vec<&CStr> = vec![
            ash::ext::descriptor_buffer::NAME,
            ash::ext::mutable_descriptor_type::NAME,
            ash::ext::mesh_shader::NAME,
            ash::amd::shader_explicit_vertex_parameter::NAME,
            ash::khr::fragment_shader_barycentric::NAME,
            ash::ext::shader_image_atomic_int64::NAME,
        ];
        wanted.retain(|n| has(n));
        let has_mesh = wanted.contains(&ash::ext::mesh_shader::NAME);
        let ext_ptrs: Vec<*const c_char> = wanted.iter().map(|n| n.as_ptr()).collect();

        // Query everything the driver supports, then enable all of it.
        let mut f11 = vk::PhysicalDeviceVulkan11Features::default();
        let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
        let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut fdb = vk::PhysicalDeviceDescriptorBufferFeaturesEXT::default();
        let mut fmut = vk::PhysicalDeviceMutableDescriptorTypeFeaturesEXT::default();
        let mut fmesh = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
        {
            let mut f2 = vk::PhysicalDeviceFeatures2::default()
                .push_next(&mut f11)
                .push_next(&mut f12)
                .push_next(&mut f13)
                .push_next(&mut fdb)
                .push_next(&mut fmut);
            if has_mesh {
                f2 = f2.push_next(&mut fmesh);
            }
            // SAFETY: the chain structs live through the call.
            unsafe { instance.get_physical_device_features2(phys, &mut f2) };
        }
        if fdb.descriptor_buffer == vk::FALSE || fmut.mutable_descriptor_type == vk::FALSE {
            return Err("descriptor buffer or mutable descriptor type feature is off".into());
        }
        // The queried structs are linked to each other from the call above; unlink them before the
        // chain for device creation is built from the same values.
        f11.p_next = std::ptr::null_mut();
        f12.p_next = std::ptr::null_mut();
        f13.p_next = std::ptr::null_mut();
        fdb.p_next = std::ptr::null_mut();
        fmut.p_next = std::ptr::null_mut();
        fmesh.p_next = std::ptr::null_mut();
        let mut f2 = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut f11)
            .push_next(&mut f12)
            .push_next(&mut f13)
            .push_next(&mut fdb)
            .push_next(&mut fmut);
        if has_mesh {
            f2 = f2.push_next(&mut fmesh);
        }
        // The base features (shaderInt64 and others) come from a plain query.
        // SAFETY: `phys` is live.
        f2.features = unsafe { instance.get_physical_device_features(phys) };
        // SAFETY: as above.
        let qprops = unsafe { instance.get_physical_device_queue_family_properties(phys) };
        let family = qprops
            .iter()
            .position(|q| q.queue_flags.contains(vk::QueueFlags::COMPUTE | vk::QueueFlags::GRAPHICS))
            .ok_or("no graphics+compute queue")? as u32;
        let prio = [1.0f32];
        let qci = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&prio)];
        let dci = vk::DeviceCreateInfo::default()
            .queue_create_infos(&qci)
            .enabled_extension_names(&ext_ptrs)
            .push_next(&mut f2);
        // SAFETY: `dci` and its chain (the queried feature structs) live through the call.
        let device = unsafe { instance.create_device(phys, &dci, None) }.map_err(|e| format!("device: {e}"))?;
        // SAFETY: the queue family and index 0 were requested above.
        let queue = unsafe { device.get_device_queue(family, 0) };
        let db = ash::ext::descriptor_buffer::Device::new(&instance, &device);
        let mut dbp = vk::PhysicalDeviceDescriptorBufferPropertiesEXT::default();
        let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut dbp);
        // SAFETY: the chain lives through the call.
        unsafe { instance.get_physical_device_properties2(phys, &mut p2) };
        // The chain pointer is not read again; drop the lifetime tie by copying the plain data.
        let db_props = vk::PhysicalDeviceDescriptorBufferPropertiesEXT { p_next: std::ptr::null_mut(), ..dbp };
        // SAFETY: as above.
        let mem_props = unsafe { instance.get_physical_device_memory_properties(phys) };
        Ok(Gpu { entry, instance, phys, device, queue, family, db, mem_props, db_props, name, extensions, has_mesh })
    }

    fn memory_type(&self, bits: u32, want: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.mem_props.memory_type_count).find(|&i| {
            bits & (1 << i) != 0 && self.mem_props.memory_types[i as usize].property_flags.contains(want)
        })
    }

    /// A host-visible, host-coherent buffer of `size` bytes, mapped, with a device address.
    pub fn host_buffer(&self, size: u64, usage: vk::BufferUsageFlags) -> Result<HostBuffer, String> {
        let bci = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: `bci` is a valid create info.
        let buffer = unsafe { self.device.create_buffer(&bci, None) }.map_err(|e| format!("buffer: {e}"))?;
        // SAFETY: `buffer` is live.
        let req = unsafe { self.device.get_buffer_memory_requirements(buffer) };
        let ty = self
            .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT)
            .ok_or("no host visible memory")?;
        let mut flags = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
        let ai = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty).push_next(&mut flags);
        // SAFETY: `ai` is valid.
        let memory = unsafe { self.device.allocate_memory(&ai, None) }.map_err(|e| format!("allocate {size}: {e}"))?;
        // SAFETY: `memory` is fresh, large enough, and bound once; the mapping covers the whole allocation.
        let ptr = unsafe {
            self.device.bind_buffer_memory(buffer, memory, 0).map_err(|e| e.to_string())?;
            self.device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(|e| e.to_string())?
        };
        let info = vk::BufferDeviceAddressInfo::default().buffer(buffer);
        // SAFETY: `buffer` was created with SHADER_DEVICE_ADDRESS.
        let address = unsafe { self.device.get_buffer_device_address(&info) };
        Ok(HostBuffer { buffer, memory, ptr: ptr.cast(), size, address })
    }

    /// Creates the descriptor set layouts and the pipeline layout of [`Layout`].
    ///
    /// `heap` is the length of each resource heap array, `immediates` the number of embedded immutable
    /// samplers in set 8.
    pub fn layout(&self, heap: u32, immediates: u32) -> Result<VkLayout, String> {
        let list = [vk::MutableDescriptorTypeListEXT::default().descriptor_types(&MUTABLE_TYPES)];
        let mut sets = Vec::new();
        for set in 0..Layout::SET_COUNT {
            let flags = vk::DescriptorSetLayoutCreateFlags::DESCRIPTOR_BUFFER_EXT;
            let layout = match set {
                Layout::SET_SAMPLER => {
                    let b = [vk::DescriptorSetLayoutBinding::default()
                        .binding(0)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .descriptor_count(Layout::SAMPLER_DESCRIPTORS)
                        .stage_flags(vk::ShaderStageFlags::ALL)];
                    self.set_layout(flags, &b, None, &[])?
                }
                Layout::SET_IMMEDIATE_SAMPLERS => {
                    let sampler = self.sampler()?;
                    let samplers = [sampler];
                    let b: Vec<_> = (0..immediates)
                        .map(|i| {
                            vk::DescriptorSetLayoutBinding::default()
                                .binding(i)
                                .descriptor_type(vk::DescriptorType::SAMPLER)
                                .descriptor_count(1)
                                .stage_flags(vk::ShaderStageFlags::ALL)
                                .immutable_samplers(&samplers)
                        })
                        .collect();
                    self.set_layout(flags | vk::DescriptorSetLayoutCreateFlags::EMBEDDED_IMMUTABLE_SAMPLERS_EXT, &b, None, &[])?
                }
                Layout::SET_SYSTEM => {
                    let b: Vec<_> = (0..3)
                        .map(|i| {
                            vk::DescriptorSetLayoutBinding::default()
                                .binding(i)
                                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                                .descriptor_count(1)
                                .stage_flags(vk::ShaderStageFlags::ALL)
                        })
                        .collect();
                    self.set_layout(flags, &b, None, &[])?
                }
                _ => {
                    let b = [vk::DescriptorSetLayoutBinding::default()
                        .binding(Layout::HEAP_BINDING)
                        .descriptor_type(vk::DescriptorType::MUTABLE_EXT)
                        .descriptor_count(heap)
                        .stage_flags(vk::ShaderStageFlags::ALL)];
                    self.set_layout(flags, &b, Some(&list), &[])?
                }
            };
            sets.push(layout);
        }
        let range = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::ALL).offset(0).size(Layout::PUSH_CONSTANT_BYTES)];
        let plci = vk::PipelineLayoutCreateInfo::default().set_layouts(&sets).push_constant_ranges(&range);
        // SAFETY: `plci` points at live handles and arrays.
        let pipeline_layout = unsafe { self.device.create_pipeline_layout(&plci, None) }.map_err(|e| format!("pipeline layout: {e}"))?;
        // SAFETY: the set layouts are live descriptor-buffer layouts.
        let size = |s: u32| unsafe { self.db.get_descriptor_set_layout_size(sets[s as usize]) };
        let heap_size = size(Layout::SET_SRV_TEXTURE);
        let (sampler_bytes, system_bytes) = (size(Layout::SET_SAMPLER), size(Layout::SET_SYSTEM));
        let layout = VkLayout {
            sets,
            pipeline_layout,
            heap_count: heap,
            heap_bytes: heap_size,
            // shortcut: assumes the descriptors of a mutable array are packed at one stride from offset 0.
            stride: heap_size / heap as u64,
            sampler_bytes,
            system_bytes,
        };
        Ok(layout)
    }

    fn set_layout(
        &self,
        flags: vk::DescriptorSetLayoutCreateFlags,
        bindings: &[vk::DescriptorSetLayoutBinding],
        mutable: Option<&[vk::MutableDescriptorTypeListEXT]>,
        _unused: &[u8],
    ) -> Result<vk::DescriptorSetLayout, String> {
        let mut m = vk::MutableDescriptorTypeCreateInfoEXT::default();
        let mut ci = vk::DescriptorSetLayoutCreateInfo::default().flags(flags).bindings(bindings);
        if let Some(l) = mutable {
            m = m.mutable_descriptor_type_lists(l);
            ci = ci.push_next(&mut m);
        }
        // SAFETY: `ci` and what it points at live through the call.
        unsafe { self.device.create_descriptor_set_layout(&ci, None) }.map_err(|e| format!("set layout: {e}"))
    }

    fn sampler(&self) -> Result<vk::Sampler, String> {
        let ci = vk::SamplerCreateInfo::default().mag_filter(vk::Filter::LINEAR).min_filter(vk::Filter::LINEAR);
        // SAFETY: `ci` is valid.
        unsafe { self.device.create_sampler(&ci, None) }.map_err(|e| e.to_string())
    }

    /// A shader module from words.
    pub fn module(&self, words: &[u32]) -> Result<vk::ShaderModule, vk::Result> {
        let ci = vk::ShaderModuleCreateInfo::default().code(words);
        // SAFETY: `ci` points at `words`, which live through the call.
        unsafe { self.device.create_shader_module(&ci, None) }
    }

    /// A compute pipeline for converted SPIR-V in `layout`.
    pub fn compute_pipeline(
        &self,
        layout: &VkLayout,
        spirv: &tessera_shaders::spirv::Spirv,
    ) -> Result<vk::Pipeline, vk::Result> {
        let module = self.module(&spirv.words)?;
        let entry = std::ffi::CString::new(spirv.entry_point.clone()).expect("entry name has no NUL");
        let mut req = vk::PipelineShaderStageRequiredSubgroupSizeCreateInfo::default().required_subgroup_size(spirv.required_wave_size);
        let mut stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(&entry);
        if spirv.required_wave_size != 0 {
            stage = stage.push_next(&mut req);
        } else if spirv.uses_subgroup_size {
            stage = stage.flags(vk::PipelineShaderStageCreateFlags::ALLOW_VARYING_SUBGROUP_SIZE);
        }
        let ci = vk::ComputePipelineCreateInfo::default()
            .flags(vk::PipelineCreateFlags::DESCRIPTOR_BUFFER_EXT)
            .stage(stage)
            .layout(layout.pipeline_layout);
        // SAFETY: `ci` points at live handles and strings.
        let r = unsafe { self.device.create_compute_pipelines(vk::PipelineCache::null(), &[ci], None) };
        // SAFETY: the module is no longer needed once pipeline creation has returned.
        unsafe { self.device.destroy_shader_module(module, None) };
        r.map(|v| v[0]).map_err(|(_, e)| e)
    }

    /// A graphics pipeline from converted shaders. `vs` and `ps` make a classic pipeline (a missing `vs` is
    /// the trivial vertex shader; a missing `ps` turns rasterization off); `ms` makes a mesh pipeline with
    /// `ps` if given.
    pub fn graphics_pipeline(
        &self,
        layout: &VkLayout,
        vs: Option<&tessera_shaders::spirv::Spirv>,
        ps: Option<&tessera_shaders::spirv::Spirv>,
        ms: Option<&tessera_shaders::spirv::Spirv>,
    ) -> Result<vk::Pipeline, vk::Result> {
        let trivial;
        let mut modules = Vec::new();
        let mut names = Vec::new();
        let mut stages_src: Vec<(vk::ShaderStageFlags, Vec<u32>, String)> = Vec::new();
        if let Some(ms) = ms {
            stages_src.push((vk::ShaderStageFlags::MESH_EXT, ms.words.clone(), ms.entry_point.clone()));
        } else {
            trivial = trivial_vs::TRIVIAL_VS.to_vec();
            match vs {
                Some(v) => stages_src.push((vk::ShaderStageFlags::VERTEX, v.words.clone(), v.entry_point.clone())),
                None => stages_src.push((vk::ShaderStageFlags::VERTEX, trivial, "main".into())),
            }
        }
        if let Some(p) = ps {
            stages_src.push((vk::ShaderStageFlags::FRAGMENT, p.words.clone(), p.entry_point.clone()));
        }
        for (_, words, name) in &stages_src {
            modules.push(self.module(words)?);
            names.push(std::ffi::CString::new(name.clone()).expect("entry name has no NUL"));
        }
        let stages: Vec<_> = stages_src
            .iter()
            .enumerate()
            .map(|(i, (stage, _, _))| vk::PipelineShaderStageCreateInfo::default().stage(*stage).module(modules[i]).name(&names[i]))
            .collect();
        let vi = vk::PipelineVertexInputStateCreateInfo::default();
        let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let rs = vk::PipelineRasterizationStateCreateInfo::default()
            .rasterizer_discard_enable(ps.is_none())
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .line_width(1.0);
        let ms_state = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let ds = vk::PipelineDepthStencilStateCreateInfo::default();
        let attach = [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA); 8];
        let blend_attachments: &[_] = if ps.is_some() { &attach } else { &[] };
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(blend_attachments);
        let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
        let formats = [vk::Format::R32G32B32A32_SFLOAT; 8];
        let color_formats: &[_] = if ps.is_some() { &formats } else { &[] };
        let mut rendering = vk::PipelineRenderingCreateInfo::default()
            .color_attachment_formats(color_formats)
            .depth_attachment_format(vk::Format::D32_SFLOAT);
        let mut ci = vk::GraphicsPipelineCreateInfo::default()
            .flags(vk::PipelineCreateFlags::DESCRIPTOR_BUFFER_EXT)
            .stages(&stages)
            .viewport_state(&vp)
            .rasterization_state(&rs)
            .multisample_state(&ms_state)
            .depth_stencil_state(&ds)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout.pipeline_layout)
            .push_next(&mut rendering);
        if ms.is_none() {
            ci = ci.vertex_input_state(&vi).input_assembly_state(&ia);
        }
        // SAFETY: `ci` points at live state structs, modules and names.
        let r = unsafe { self.device.create_graphics_pipelines(vk::PipelineCache::null(), &[ci], None) };
        for m in modules {
            // SAFETY: the modules are no longer needed once pipeline creation has returned.
            unsafe { self.device.destroy_shader_module(m, None) };
        }
        r.map(|v| v[0]).map_err(|(_, e)| e)
    }

    /// Writes a storage buffer descriptor for `address`/`range` to `dst`.
    pub fn storage_buffer_descriptor(&self, address: u64, range: u64, dst: &mut [u8]) {
        let addr = vk::DescriptorAddressInfoEXT::default().address(address).range(range);
        let info = vk::DescriptorGetInfoEXT::default()
            .ty(vk::DescriptorType::STORAGE_BUFFER)
            .data(vk::DescriptorDataEXT { p_storage_buffer: &addr });
        // SAFETY: `dst` is at least the descriptor size (checked by the caller against `db_props`), and
        // `addr` outlives the call.
        unsafe { self.db.get_descriptor(&info, dst) };
    }

    /// Binds the descriptor buffers and sets the offsets of every set of the layout.
    ///
    /// # Safety
    /// `cb` is a command buffer in the recording state; the buffers outlive its execution.
    unsafe fn bind_descriptors(
        &self,
        cb: vk::CommandBuffer,
        point: vk::PipelineBindPoint,
        layout: &VkLayout,
        heaps: &Heaps,
    ) {
        let (resource, system_offset, sampler) = (heaps.resource, heaps.system_offset, heaps.sampler);
        let bindings = [
            vk::DescriptorBufferBindingInfoEXT::default()
                .address(resource.address)
                .usage(vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT),
            vk::DescriptorBufferBindingInfoEXT::default()
                .address(sampler.address)
                .usage(vk::BufferUsageFlags::SAMPLER_DESCRIPTOR_BUFFER_EXT),
        ];
        // SAFETY: per the function's contract; the arrays live through the calls.
        unsafe {
            self.db.cmd_bind_descriptor_buffers(cb, &bindings);
            for set in 0..Layout::SET_COUNT {
                if set == Layout::SET_IMMEDIATE_SAMPLERS {
                    // Embedded immutable samplers are bound without a buffer.
                    self.db.cmd_bind_descriptor_buffer_embedded_samplers(cb, point, layout.pipeline_layout, set);
                    continue;
                }
                let index = u32::from(set == Layout::SET_SAMPLER);
                let offset = if set == Layout::SET_SYSTEM { system_offset } else { 0 };
                self.db.cmd_set_descriptor_buffer_offsets(cb, point, layout.pipeline_layout, set, &[index], &[offset]);
            }
        }
    }

    /// Runs one dispatch of `pipeline` and waits for it.
    ///
    /// `push` is the whole push constant block.
    pub fn dispatch(
        &self,
        layout: &VkLayout,
        pipeline: vk::Pipeline,
        heaps: &Heaps,
        push: &[u32],
        groups: [u32; 3],
    ) -> Result<(), String> {
        let d = &self.device;
        let pci = vk::CommandPoolCreateInfo::default().queue_family_index(self.family);
        // SAFETY: valid create info; the pool is destroyed below.
        let pool = unsafe { d.create_command_pool(&pci, None) }.map_err(|e| e.to_string())?;
        let ai = vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1);
        // SAFETY: the pool is live.
        let cb = unsafe { d.allocate_command_buffers(&ai) }.map_err(|e| e.to_string())?[0];
        let bytes: Vec<u8> = push.iter().flat_map(|w| w.to_le_bytes()).collect();
        // SAFETY: all handles are live; the command buffer is recorded once and submitted once; the
        // slices passed live through the calls; the fence wait below keeps resources alive until done.
        unsafe {
            let bi = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            d.begin_command_buffer(cb, &bi).map_err(|e| e.to_string())?;
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind_descriptors(cb, vk::PipelineBindPoint::COMPUTE, layout, heaps);
            d.cmd_push_constants(cb, layout.pipeline_layout, vk::ShaderStageFlags::ALL, 0, &bytes);
            d.cmd_dispatch(cb, groups[0], groups[1], groups[2]);
            d.end_command_buffer(cb).map_err(|e| e.to_string())?;
            let fence = d.create_fence(&vk::FenceCreateInfo::default(), None).map_err(|e| e.to_string())?;
            let cbs = [cb];
            let submit = [vk::SubmitInfo::default().command_buffers(&cbs)];
            let r = d
                .queue_submit(self.queue, &submit, fence)
                .and_then(|()| d.wait_for_fences(&[fence], true, 10_000_000_000));
            d.destroy_fence(fence, None);
            d.destroy_command_pool(pool, None);
            r.map_err(|e| format!("submit/wait: {e}"))
        }
    }

    /// Draws one triangle list of `vertices` vertices with `pipeline` into a fresh `extent` x `extent`
    /// RGBA32F image cleared to -1 and returns its pixels (4 floats each, row by row).
    pub fn draw(
        &self,
        layout: &VkLayout,
        pipeline: vk::Pipeline,
        heaps: &Heaps,
        push: &[u32],
        vertices: u32,
        extent: u32,
    ) -> Result<Vec<f32>, String> {
        let d = &self.device;
        let ici = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R32G32B32A32_SFLOAT)
            .extent(vk::Extent3D { width: extent, height: extent, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC);
        let bytes = extent as u64 * extent as u64 * 16;
        let readback = self.host_buffer(bytes, vk::BufferUsageFlags::TRANSFER_DST)?;
        let push_bytes: Vec<u8> = push.iter().flat_map(|w| w.to_le_bytes()).collect();
        // SAFETY: every handle is created here and destroyed after the fence wait; slices live through
        // their calls; the recorded commands touch only these objects and the caller's live buffers.
        unsafe {
            let image = d.create_image(&ici, None).map_err(|e| e.to_string())?;
            let req = d.get_image_memory_requirements(image);
            let ty = self
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .ok_or("no device local memory")?;
            let mem = d
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None)
                .map_err(|e| e.to_string())?;
            d.bind_image_memory(image, mem, 0).map_err(|e| e.to_string())?;
            let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(vk::Format::R32G32B32A32_SFLOAT)
                        .subresource_range(range),
                    None,
                )
                .map_err(|e| e.to_string())?;
            let pool = d
                .create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(self.family), None)
                .map_err(|e| e.to_string())?;
            let cb = d
                .allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1))
                .map_err(|e| e.to_string())?[0];
            d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .map_err(|e| e.to_string())?;
            let barrier = |old, new, src, dst| {
                vk::ImageMemoryBarrier::default()
                    .old_layout(old)
                    .new_layout(new)
                    .src_access_mask(src)
                    .dst_access_mask(dst)
                    .image(image)
                    .subresource_range(range)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            };
            d.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier(vk::ImageLayout::UNDEFINED, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::AccessFlags::empty(), vk::AccessFlags::COLOR_ATTACHMENT_WRITE)],
            );
            let clear = vk::ClearValue { color: vk::ClearColorValue { float32: [-1.0; 4] } };
            let attachments = [vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(clear)];
            let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: extent, height: extent } };
            let ri = vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&attachments);
            d.cmd_begin_rendering(cb, &ri);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pipeline);
            self.bind_descriptors(cb, vk::PipelineBindPoint::GRAPHICS, layout, heaps);
            d.cmd_push_constants(cb, layout.pipeline_layout, vk::ShaderStageFlags::ALL, 0, &push_bytes);
            d.cmd_set_viewport(cb, 0, &[vk::Viewport { x: 0.0, y: 0.0, width: extent as f32, height: extent as f32, min_depth: 0.0, max_depth: 1.0 }]);
            d.cmd_set_scissor(cb, 0, &[area]);
            d.cmd_draw(cb, vertices, 1, 0, 0);
            d.cmd_end_rendering(cb);
            d.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::AccessFlags::COLOR_ATTACHMENT_WRITE, vk::AccessFlags::TRANSFER_READ)],
            );
            let copy = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
                .image_extent(vk::Extent3D { width: extent, height: extent, depth: 1 });
            d.cmd_copy_image_to_buffer(cb, image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, readback.buffer, &[copy]);
            d.end_command_buffer(cb).map_err(|e| e.to_string())?;
            let fence = d.create_fence(&vk::FenceCreateInfo::default(), None).map_err(|e| e.to_string())?;
            let cbs = [cb];
            let r = d
                .queue_submit(self.queue, &[vk::SubmitInfo::default().command_buffers(&cbs)], fence)
                .and_then(|()| d.wait_for_fences(&[fence], true, 10_000_000_000));
            d.destroy_fence(fence, None);
            d.destroy_command_pool(pool, None);
            d.destroy_image_view(view, None);
            d.destroy_image(image, None);
            d.free_memory(mem, None);
            r.map_err(|e| format!("submit/wait: {e}"))?;
        }
        Ok(readback.bytes().as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
    }
}

/// The buffers a draw or dispatch binds as descriptor buffers.
pub struct Heaps<'a> {
    /// Holds the resource heap at offset 0 and the system set at `system_offset`.
    pub resource: &'a HostBuffer,
    pub system_offset: u64,
    /// Holds the sampler heap.
    pub sampler: &'a HostBuffer,
}

/// A mapped host buffer.
pub struct HostBuffer {
    pub buffer: vk::Buffer,
    pub memory: vk::DeviceMemory,
    pub ptr: *mut u8,
    pub size: u64,
    pub address: u64,
}

impl HostBuffer {
    /// The bytes of the mapping.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping covers `size` bytes for the life of the buffer; the tests use it from one
        // thread and not while the GPU is running.
        unsafe { std::slice::from_raw_parts(self.ptr, self.size as usize) }
    }

    /// The bytes of the mapping, for writing.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as for `bytes`, and `&mut self` makes this the only reference.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.size as usize) }
    }
}

/// The set layouts, the pipeline layout and the sizes that follow from them.
pub struct VkLayout {
    pub sets: Vec<vk::DescriptorSetLayout>,
    pub pipeline_layout: vk::PipelineLayout,
    pub heap_count: u32,
    pub heap_bytes: u64,
    pub stride: u64,
    pub sampler_bytes: u64,
    pub system_bytes: u64,
}
