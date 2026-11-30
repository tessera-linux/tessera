//! The Vulkan device (architecture section 6.3), shared with the pool.
//!
//! The pool owns the `Arc<tessera_pool::Gpu>` it allocates on. The renderer needs more of the device
//! than `tessera_pool::Gpu::new` enables (descriptor buffers, mutable descriptor types, the shader
//! features of the converted modules). [`create_shared_gpu`] makes a device with all of them and hands the
//! pool a `Gpu` that wraps it, so there is one device and buffers bound to pool memory are usable in the
//! renderer's command buffers.
//!
//! // shortcut: `tessera_pool::Gpu` has no constructor that takes an existing device, and this crate may
//! not change the pool. [`adopt`] builds the pool's struct from a private mirror of its field list and
//! checks the result through the pool's public accessors. This relies on two structs with the same field
//! types in the same order having the same layout, which Rust does not promise. When the pool offers a
//! constructor (device, instance, queue family, queue, sparse and dynamic rendering flags), replace
//! `adopt` with it. If the pool's `Gpu` gains or loses a field, the size check in `adopt` fails at run
//! time with a message and nothing is built.

use crate::RenderError;
use ash::{Device, Entry, Instance, khr, vk};
use std::ffi::{CStr, c_char};
use std::sync::{Arc, Mutex};
use tessera_pool::Gpu as PoolGpu;
use tessera_shaders::Layout;

/// The extensions the pool needs.
const POOL_EXTENSIONS: [&CStr; 2] = [c"VK_KHR_external_memory_fd", c"VK_EXT_external_memory_dma_buf"];

/// The same field list, in the same order, as `tessera_pool::Gpu` (crates/tessera-pool/src/gpu.rs).
#[allow(dead_code)]
struct GpuMirror {
    _entry: Entry,
    instance: Instance,
    physical: vk::PhysicalDevice,
    device: Device,
    queue_family: u32,
    memory_props: vk::PhysicalDeviceMemoryProperties,
    device_name: String,
    max_allocation: u64,
    sparse: bool,
    dynamic_rendering: bool,
    buffer_device_address: bool,
    timestamp_bits: u32,
    timestamp_period: f32,
    bind_family: Option<u32>,
    queue: Mutex<vk::Queue>,
    bind_queue: Option<Mutex<vk::Queue>>,
    fd_ext: khr::external_memory_fd::Device,
}

/// Wraps a device we made in the pool's `Gpu` type. See the module notes: this is a shortcut.
fn adopt(m: GpuMirror) -> Result<Arc<PoolGpu>, RenderError> {
    if std::mem::size_of::<GpuMirror>() != std::mem::size_of::<PoolGpu>() || std::mem::align_of::<GpuMirror>() != std::mem::align_of::<PoolGpu>() {
        return Err(RenderError::Device(format!(
            "tessera_pool::Gpu has a different size ({}) than the mirror this crate expects ({}): the pool changed, see device.rs",
            std::mem::size_of::<PoolGpu>(),
            std::mem::size_of::<GpuMirror>()
        )));
    }
    let (handle, family, max_alloc, queue, name) =
        (m.device.handle(), m.queue_family, m.max_allocation, *m.queue.lock().unwrap_or_else(|p| p.into_inner()), m.device_name.clone());
    let m = std::mem::ManuallyDrop::new(m);
    // SAFETY: the sizes and alignments are equal (checked above) and the field types and order are
    // copied from the pool's definition; the accessors below confirm that the public fields and the
    // private queue read back as written. `m` is not dropped, so every field is owned by the copy only.
    let gpu: PoolGpu = unsafe { std::ptr::read((&raw const *m).cast::<PoolGpu>()) };
    let ok = gpu.device.handle() == handle
        && gpu.queue_family == family
        && gpu.max_allocation == max_alloc
        && gpu.device_name == name
        && *gpu.lock_queue() == queue;
    if !ok {
        // The pieces now belong to `gpu`, whose drop would destroy a device through wrong fields.
        std::mem::forget(gpu);
        return Err(RenderError::Device("the pool's Gpu does not read back as built: its layout changed, see device.rs".into()));
    }
    Ok(Arc::new(gpu))
}

/// Descriptor buffer properties the renderer uses, copied out of the Vulkan structure.
#[derive(Clone, Copy, Debug, Default)]
pub struct DescriptorSizes {
    /// Bytes of a sampled image descriptor.
    pub sampled_image: usize,
    /// Bytes of a storage image descriptor.
    pub storage_image: usize,
    /// Bytes of a uniform buffer descriptor.
    pub uniform_buffer: usize,
    /// Bytes of a storage buffer descriptor.
    pub storage_buffer: usize,
    /// Bytes of a uniform texel buffer descriptor.
    pub uniform_texel_buffer: usize,
    /// Bytes of a storage texel buffer descriptor.
    pub storage_texel_buffer: usize,
    /// Bytes of a sampler descriptor.
    pub sampler: usize,
    /// Required alignment of descriptor buffer offsets.
    pub offset_alignment: u64,
}

/// What the instance and the device are made with besides what the renderer always needs.
#[derive(Clone, Copy, Debug, Default)]
pub struct GpuOptions {
    /// Enable `VK_KHR_surface` and `VK_KHR_wayland_surface` on the instance and `VK_KHR_swapchain` on the device, so that a
    /// window can be shown from the same device (`present.rs`). Replay leaves it off and stays headless. When the
    /// loader lacks an extension the device is made without them ([`surface_enabled`] says which).
    pub surface: bool,
}

static SURFACE_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True when the last [`create_shared_gpu_with`] enabled the surface and swapchain extensions.
pub fn surface_enabled() -> bool {
    SURFACE_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Creates the shared device and the pool's view of it.
pub fn create_shared_gpu() -> Result<Arc<PoolGpu>, RenderError> {
    create_shared_gpu_with(&GpuOptions::default())
}

/// As [`create_shared_gpu`], with `opts`.
pub fn create_shared_gpu_with(opts: &GpuOptions) -> Result<Arc<PoolGpu>, RenderError> {
    // SAFETY: loading the Vulkan loader runs its initialisers; nothing else here depends on them.
    let entry = unsafe { Entry::load() }.map_err(|e| RenderError::Device(format!("no Vulkan loader: {e}")))?;
    let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
    let mut instance_exts: Vec<*const c_char> = Vec::new();
    if opts.surface {
        // SAFETY: a plain query of the loader.
        let have = unsafe { entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();
        let has = |n: &CStr| have.iter().any(|x| x.extension_name_as_c_str().is_ok_and(|e| e == n));
        // A window of our own is a Wayland surface; the title's own Wine window is an X11 drawable reached through xcb
        // (`present.rs`, docs/research/27-one-window.md). Either is enough.
        let wayland = has(khr::wayland_surface::NAME);
        let xcb = has(khr::xcb_surface::NAME);
        if has(khr::surface::NAME) && (wayland || xcb) {
            instance_exts.push(khr::surface::NAME.as_ptr());
            if wayland {
                instance_exts.push(khr::wayland_surface::NAME.as_ptr());
            }
            if xcb {
                instance_exts.push(khr::xcb_surface::NAME.as_ptr());
            }
        }
    }
    let surface = !instance_exts.is_empty();
    let ici = vk::InstanceCreateInfo::default().application_info(&app).enabled_extension_names(&instance_exts);
    // SAFETY: `ici` and what it points at live through the call.
    let instance = unsafe { entry.create_instance(&ici, None) }.map_err(|e| RenderError::Device(format!("vkCreateInstance: {e}")))?;
    match build(entry.clone(), instance.clone(), surface) {
        Ok(m) => {
            SURFACE_ENABLED.store(m.swapchain, std::sync::atomic::Ordering::Relaxed);
            adopt(m.gpu)
        }
        Err(e) => {
            // SAFETY: nothing made from the instance is left on this path.
            unsafe { instance.destroy_instance(None) };
            Err(e)
        }
    }
}

struct Built {
    gpu: GpuMirror,
    /// The device has `VK_KHR_swapchain` and the instance the surface extensions.
    swapchain: bool,
}

fn build(entry: Entry, instance: Instance, surface: bool) -> Result<Built, RenderError> {
    let dev_err = |what: &str, e: vk::Result| RenderError::Device(format!("{what}: {e}"));
    // SAFETY: `instance` is live; every handle passed below was returned by it.
    unsafe {
        let devices = instance.enumerate_physical_devices().map_err(|e| dev_err("enumerate devices", e))?;
        if devices.is_empty() {
            return Err(RenderError::Device("no Vulkan device".into()));
        }
        let wanted: Option<usize> = std::env::var("TESSERA_VK_DEVICE").ok().and_then(|s| s.parse().ok());
        let physical = match wanted {
            Some(i) if i < devices.len() => devices[i],
            _ => devices
                .iter()
                .copied()
                .find(|&d| instance.get_physical_device_properties(d).device_type == vk::PhysicalDeviceType::DISCRETE_GPU)
                .unwrap_or(devices[0]),
        };
        let props = instance.get_physical_device_properties(physical);
        let device_name = props.device_name_as_c_str().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
        let have = instance.enumerate_device_extension_properties(physical).map_err(|e| dev_err("enumerate extensions", e))?;
        let has = |n: &CStr| have.iter().any(|x| x.extension_name_as_c_str().is_ok_and(|e| e == n));
        for need in POOL_EXTENSIONS.iter().copied().chain([ash::ext::descriptor_buffer::NAME, ash::ext::mutable_descriptor_type::NAME]) {
            if !has(need) {
                return Err(RenderError::Device(format!("{device_name}: missing {}", need.to_string_lossy())));
            }
        }
        let mut wanted_ext: Vec<&CStr> = POOL_EXTENSIONS.to_vec();
        wanted_ext.extend([ash::ext::descriptor_buffer::NAME, ash::ext::mutable_descriptor_type::NAME]);
        for opt in [
            ash::ext::mesh_shader::NAME,
            ash::amd::shader_explicit_vertex_parameter::NAME,
            ash::khr::fragment_shader_barycentric::NAME,
            ash::ext::shader_image_atomic_int64::NAME,
        ] {
            if has(opt) {
                wanted_ext.push(opt);
            }
        }
        let swapchain = surface && has(khr::swapchain::NAME);
        if swapchain {
            wanted_ext.push(khr::swapchain::NAME);
        }
        // TESSERA_PIPE_STATS: the extension and its feature, only when asked for and supported.
        let mut fpe = vk::PhysicalDevicePipelineExecutablePropertiesFeaturesKHR::default();
        let mut pipe_stats = false;
        if *crate::pipestats::selection() != crate::pipestats::Selection::Off {
            if has(khr::pipeline_executable_properties::NAME) {
                let mut q = vk::PhysicalDeviceFeatures2::default().push_next(&mut fpe);
                instance.get_physical_device_features2(physical, &mut q);
                pipe_stats = fpe.pipeline_executable_info == vk::TRUE;
            }
            if pipe_stats {
                wanted_ext.push(khr::pipeline_executable_properties::NAME);
            } else {
                eprintln!("tessera-pipestats: {device_name} does not support VK_KHR_pipeline_executable_properties; TESSERA_PIPE_STATS is off");
            }
        }
        crate::pipestats::set_device_enabled(pipe_stats);
        let has_mesh = wanted_ext.contains(&ash::ext::mesh_shader::NAME);
        let ext_ptrs: Vec<*const c_char> = wanted_ext.iter().map(|n| n.as_ptr()).collect();

        let families = instance.get_physical_device_queue_family_properties(physical);
        let gc = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
        let queue_family = families
            .iter()
            .position(|f| f.queue_flags.contains(gc | vk::QueueFlags::SPARSE_BINDING))
            .or_else(|| families.iter().position(|f| f.queue_flags.contains(gc)))
            .ok_or_else(|| RenderError::Device(format!("{device_name}: no graphics queue")))? as u32;
        let family_props = families[queue_family as usize];
        let supported = instance.get_physical_device_features(physical);
        let sparse = family_props.queue_flags.contains(vk::QueueFlags::SPARSE_BINDING)
            && supported.sparse_binding == vk::TRUE
            && supported.sparse_residency_buffer == vk::TRUE
            && supported.sparse_residency_aliased == vk::TRUE;

        // Ask what the driver supports, then enable all of it (as the shader tests do).
        let mut f11 = vk::PhysicalDeviceVulkan11Features::default();
        let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
        let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut fdb = vk::PhysicalDeviceDescriptorBufferFeaturesEXT::default();
        let mut fmut = vk::PhysicalDeviceMutableDescriptorTypeFeaturesEXT::default();
        let mut fmesh = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
        {
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f11).push_next(&mut f12).push_next(&mut f13).push_next(&mut fdb).push_next(&mut fmut);
            if has_mesh {
                f2 = f2.push_next(&mut fmesh);
            }
            instance.get_physical_device_features2(physical, &mut f2);
        }
        if fdb.descriptor_buffer == vk::FALSE || fmut.mutable_descriptor_type == vk::FALSE {
            return Err(RenderError::Device(format!("{device_name}: descriptor buffer or mutable descriptor type is off")));
        }
        if f12.buffer_device_address == vk::FALSE {
            return Err(RenderError::Device(format!("{device_name}: bufferDeviceAddress is off")));
        }
        let dynamic_rendering = f13.dynamic_rendering == vk::TRUE;
        if !dynamic_rendering {
            return Err(RenderError::Device(format!("{device_name}: dynamic rendering is off")));
        }
        // The queried structs link to each other; unlink them before they form the creation chain.
        f11.p_next = std::ptr::null_mut();
        f12.p_next = std::ptr::null_mut();
        f13.p_next = std::ptr::null_mut();
        fdb.p_next = std::ptr::null_mut();
        fmut.p_next = std::ptr::null_mut();
        fmesh.p_next = std::ptr::null_mut();
        let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f11).push_next(&mut f12).push_next(&mut f13).push_next(&mut fdb).push_next(&mut fmut);
        if has_mesh {
            f2 = f2.push_next(&mut fmesh);
        }
        if pipe_stats {
            fpe.p_next = std::ptr::null_mut();
            f2 = f2.push_next(&mut fpe);
        }
        f2.features = supported;
        f2.features.robust_buffer_access = vk::FALSE;
        f2.features.sparse_binding = sparse as u32;
        f2.features.sparse_residency_buffer = sparse as u32;
        f2.features.sparse_residency_aliased = sparse as u32;
        let prio = [1.0f32];
        let qci = [vk::DeviceQueueCreateInfo::default().queue_family_index(queue_family).queue_priorities(&prio)];
        let dci = vk::DeviceCreateInfo::default().queue_create_infos(&qci).enabled_extension_names(&ext_ptrs).push_next(&mut f2);
        let device = instance.create_device(physical, &dci, None).map_err(|e| dev_err("vkCreateDevice", e))?;
        let queue = device.get_device_queue(queue_family, 0);
        let mut m3 = vk::PhysicalDeviceMaintenance3Properties::default();
        let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut m3);
        instance.get_physical_device_properties2(physical, &mut p2);
        Ok(Built { swapchain, gpu: GpuMirror {
            _entry: entry,
            memory_props: instance.get_physical_device_memory_properties(physical),
            fd_ext: khr::external_memory_fd::Device::new(&instance, &device),
            instance,
            physical,
            device,
            queue_family,
            device_name,
            max_allocation: m3.max_memory_allocation_size,
            sparse,
            dynamic_rendering,
            // Checked above: the renderer's device is not made without the feature.
            buffer_device_address: true,
            timestamp_bits: family_props.timestamp_valid_bits,
            timestamp_period: props.limits.timestamp_period,
            // shortcut: no separate sparse-binding queue; the pool binds on the graphics queue.
            bind_family: None,
            queue: Mutex::new(queue),
            bind_queue: None,
        } })
    }
}

/// The device handles the renderer uses, on top of the pool's `Gpu`.
pub struct RenderDevice {
    /// The device, shared with the pool.
    pub gpu: Arc<PoolGpu>,
    /// `VK_EXT_descriptor_buffer` entry points.
    pub db: ash::ext::descriptor_buffer::Device,
    /// `VK_EXT_mesh_shader` entry points (usable only when the device was made with the extension; a
    /// mesh pipeline exists only then).
    pub mesh: ash::ext::mesh_shader::Device,
    /// `VK_KHR_pipeline_executable_properties` entry points; present only when `TESSERA_PIPE_STATS` is on and the device has them.
    pub pipe_exec: Option<khr::pipeline_executable_properties::Device>,
    /// Descriptor sizes of this device.
    pub sizes: DescriptorSizes,
    layouts: Mutex<std::collections::HashMap<u32, Arc<VkLayout>>>,
    /// Descriptors in each heap array of the set layouts (see [`RenderDevice::set_heap_slots`]).
    heap_slots: std::sync::atomic::AtomicU32,
}

impl RenderDevice {
    /// Reads the descriptor buffer properties of the device behind `gpu`, which must have been made by
    /// [`create_shared_gpu`].
    pub fn new(gpu: Arc<PoolGpu>) -> RenderDevice {
        let db = ash::ext::descriptor_buffer::Device::new(&gpu.instance, &gpu.device);
        let mut dbp = vk::PhysicalDeviceDescriptorBufferPropertiesEXT::default();
        let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut dbp);
        // SAFETY: the chain lives through the call.
        unsafe { gpu.instance.get_physical_device_properties2(gpu.physical, &mut p2) };
        let sizes = DescriptorSizes {
            sampled_image: dbp.sampled_image_descriptor_size,
            storage_image: dbp.storage_image_descriptor_size,
            uniform_buffer: dbp.uniform_buffer_descriptor_size,
            storage_buffer: dbp.storage_buffer_descriptor_size,
            uniform_texel_buffer: dbp.uniform_texel_buffer_descriptor_size,
            storage_texel_buffer: dbp.storage_texel_buffer_descriptor_size,
            sampler: dbp.sampler_descriptor_size,
            offset_alignment: dbp.descriptor_buffer_offset_alignment,
        };
        let mesh = ash::ext::mesh_shader::Device::new(&gpu.instance, &gpu.device);
        let pipe_exec = crate::pipestats::device_enabled().then(|| khr::pipeline_executable_properties::Device::new(&gpu.instance, &gpu.device));
        RenderDevice { gpu, db, mesh, pipe_exec, sizes, layouts: Mutex::new(Default::default()), heap_slots: std::sync::atomic::AtomicU32::new(Layout::HEAP_DESCRIPTORS) }
    }

    /// The Vulkan device.
    pub fn dev(&self) -> &Device {
        &self.gpu.device
    }

    /// Sets the length of every heap array in the set layouts. It must cover the largest shader-visible
    /// view heap of the trace (`docs/research/08`, Round 2), so the replay calls it after reading the
    /// trace and before any layout is made. Fails when a layout already exists with another length.
    ///
    /// The seven mutable heap sets make `7 * slots` descriptors in one pipeline layout. The limit
    /// `maxPerStageUpdateAfterBindResources` (8,388,606 on the target, research/07) allows 1,198,372
    /// slots per set; the title's heap has 1,245,184. The length is nevertheless the title's, because a
    /// shorter array makes a read of a real slot lie outside the layout. Whether RADV refuses a layout
    /// above the limit is not measured: a refusal shows as an error from `vkCreatePipelineLayout`, which
    /// the replay reports with this explanation.
    pub fn set_heap_slots(&self, slots: u32) -> Result<(), RenderError> {
        let map = self.layouts.lock().unwrap_or_else(|p| p.into_inner());
        let cur = self.heap_slots.load(std::sync::atomic::Ordering::Relaxed);
        if !map.is_empty() && cur != slots {
            return Err(RenderError::Device(format!("heap slots {slots} asked for after layouts with {cur} were made")));
        }
        self.heap_slots.store(slots.max(1), std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// Descriptors in each heap array of the set layouts (the default until [`RenderDevice::set_heap_slots`]).
    pub fn heap_slots(&self) -> u32 {
        self.heap_slots.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The pipeline layout for shaders that read `immediates` immediate samplers (made on first use).
    pub fn layout(&self, immediates: u32) -> Result<Arc<VkLayout>, RenderError> {
        let mut map = self.layouts.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(l) = map.get(&immediates) {
            return Ok(l.clone());
        }
        let l = Arc::new(self.make_layout(self.heap_slots.load(std::sync::atomic::Ordering::Relaxed), immediates)?);
        map.insert(immediates, l.clone());
        Ok(l)
    }

    fn make_layout(&self, heap: u32, immediates: u32) -> Result<VkLayout, RenderError> {
        const MUTABLE_TYPES: [vk::DescriptorType; 6] = [
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::STORAGE_IMAGE,
            vk::DescriptorType::UNIFORM_TEXEL_BUFFER,
            vk::DescriptorType::STORAGE_TEXEL_BUFFER,
            vk::DescriptorType::UNIFORM_BUFFER,
            vk::DescriptorType::STORAGE_BUFFER,
        ];
        let d = self.dev();
        let e = |what: &str, r: vk::Result| RenderError::Device(format!("{what}: {r}"));
        let list = [vk::MutableDescriptorTypeListEXT::default().descriptor_types(&MUTABLE_TYPES)];
        let set_layout = |flags: vk::DescriptorSetLayoutCreateFlags, bindings: &[vk::DescriptorSetLayoutBinding], mutable: Option<&[vk::MutableDescriptorTypeListEXT]>| {
            let mut m = vk::MutableDescriptorTypeCreateInfoEXT::default();
            let mut ci = vk::DescriptorSetLayoutCreateInfo::default().flags(flags).bindings(bindings);
            if let Some(l) = mutable {
                m = m.mutable_descriptor_type_lists(l);
                ci = ci.push_next(&mut m);
            }
            // SAFETY: `ci` and what it points at live through the call.
            unsafe { d.create_descriptor_set_layout(&ci, None) }.map_err(|r| e("set layout", r))
        };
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
                    set_layout(flags, &b, None)?
                }
                Layout::SET_IMMEDIATE_SAMPLERS => {
                    let ci = vk::SamplerCreateInfo::default().mag_filter(vk::Filter::LINEAR).min_filter(vk::Filter::LINEAR);
                    // SAFETY: `ci` is valid.
                    let sampler = unsafe { d.create_sampler(&ci, None) }.map_err(|r| e("sampler", r))?;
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
                    set_layout(flags | vk::DescriptorSetLayoutCreateFlags::EMBEDDED_IMMUTABLE_SAMPLERS_EXT, &b, None)?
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
                    set_layout(flags, &b, None)?
                }
                _ => {
                    let b = [vk::DescriptorSetLayoutBinding::default()
                        .binding(Layout::HEAP_BINDING)
                        .descriptor_type(vk::DescriptorType::MUTABLE_EXT)
                        .descriptor_count(heap)
                        .stage_flags(vk::ShaderStageFlags::ALL)];
                    set_layout(flags, &b, Some(&list))?
                }
            };
            sets.push(layout);
        }
        let range = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::ALL).offset(0).size(Layout::PUSH_CONSTANT_BYTES)];
        let plci = vk::PipelineLayoutCreateInfo::default().set_layouts(&sets).push_constant_ranges(&range);
        // SAFETY: `plci` points at live handles and arrays.
        let pipeline_layout = unsafe { d.create_pipeline_layout(&plci, None) }.map_err(|r| e(&format!("pipeline layout with 7 mutable heap sets of {heap} slots ({} descriptors; research/07 gives the device limit maxPerStageUpdateAfterBindResources as 8,388,606)", 7 * u64::from(heap)), r))?;
        // SAFETY: the set layouts are live descriptor-buffer layouts.
        let size = |s: u32| unsafe { self.db.get_descriptor_set_layout_size(sets[s as usize]) };
        let heap_bytes = size(Layout::SET_SRV_TEXTURE);
        let (sampler_bytes, system_bytes) = (size(Layout::SET_SAMPLER), size(Layout::SET_SYSTEM));
        // SAFETY: the set layout is a live descriptor-buffer layout and the bindings 0 to 2 exist in it.
        let system_offsets = [0u32, 1, 2].map(|b| unsafe { self.db.get_descriptor_set_layout_binding_offset(sets[Layout::SET_SYSTEM as usize], b) });
        Ok(VkLayout {
            sets,
            pipeline_layout,
            heap_count: heap,
            // shortcut: assumes the descriptors of a mutable array are packed at one stride from offset 0
            // (the shader tests found 64 bytes on RADV).
            stride: heap_bytes / u64::from(heap),
            sampler_bytes,
            system_bytes,
            system_offsets,
            immediates,
        })
    }

    /// The memory type for a buffer that the CPU writes and the GPU reads.
    pub fn host_memory_type(&self, bits: u32) -> Option<u32> {
        self.gpu.find_memory_type(bits, vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT, vk::MemoryPropertyFlags::empty())
    }

    /// The memory type for a host buffer of `usage`. Descriptor buffers (resource and sampler) go to video
    /// memory the CPU can map when `TESSERA_DESC_BUF_VRAM=1`; every other buffer, and descriptor buffers
    /// without the switch, take [`Self::host_memory_type`], which on RADV is system memory (heap 0), so
    /// every descriptor a shader fetches crosses the bus. The CPU only writes descriptor buffers (the
    /// compare reads a shadow), so uncached reads are not a cost here.
    fn host_memory_type_for(&self, bits: u32, usage: vk::BufferUsageFlags) -> Option<u32> {
        let desc = vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT | vk::BufferUsageFlags::SAMPLER_DESCRIPTOR_BUFFER_EXT;
        if usage.intersects(desc) && desc_buf_vram() {
            let want = vk::MemoryPropertyFlags::DEVICE_LOCAL | vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            if let Some(t) = self.gpu.find_memory_type(bits, want, vk::MemoryPropertyFlags::empty()) {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| eprintln!("tessera: descriptor buffers in video memory, memory type {t} (TESSERA_DESC_BUF_VRAM=1)"));
                return Some(t);
            }
        }
        self.host_memory_type(bits)
    }

    /// A host-visible coherent buffer with a device address.
    pub fn host_buffer(&self, size: u64, usage: vk::BufferUsageFlags) -> Result<HostBuf, RenderError> {
        let d = self.dev();
        let e = |what: &str, r: vk::Result| RenderError::Device(format!("{what}: {r}"));
        let bci = vk::BufferCreateInfo::default().size(size.max(16)).usage(usage | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS).sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: valid create info; the objects are destroyed in `HostBuf::drop`.
        unsafe {
            let buffer = d.create_buffer(&bci, None).map_err(|r| e("buffer", r))?;
            let req = d.get_buffer_memory_requirements(buffer);
            let ty = self.host_memory_type_for(req.memory_type_bits, usage).ok_or_else(|| RenderError::Device("no host visible memory".into()))?;
            let mut flags = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
            let ai = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty).push_next(&mut flags);
            let memory = d.allocate_memory(&ai, None).map_err(|r| e("allocate", r))?;
            d.bind_buffer_memory(buffer, memory, 0).map_err(|r| e("bind", r))?;
            let ptr = d.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(|r| e("map", r))?;
            let address = d.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buffer));
            if std::env::var_os("TESSERA_ADDRS").is_some() {
                eprintln!("tessera: host buffer {address:#x}..{:#x} usage {:#x}", address + size.max(16), usage.as_raw());
            }
            crate::memprobe::host_buf_made(size.max(16));
            Ok(HostBuf { gpu: self.gpu.clone(), buffer, memory, ptr: ptr.cast(), size: size.max(16), address })
        }
    }
}

/// The set layouts, the pipeline layout and the sizes that follow from them.
pub struct VkLayout {
    /// The ten set layouts.
    pub sets: Vec<vk::DescriptorSetLayout>,
    /// The pipeline layout over them and the push constants.
    pub pipeline_layout: vk::PipelineLayout,
    /// Descriptors in each heap array.
    pub heap_count: u32,
    /// Bytes between two heap slots on the host.
    pub stride: u64,
    /// Bytes of the sampler set.
    pub sampler_bytes: u64,
    /// Bytes of the system set.
    pub system_bytes: u64,
    /// Byte offset of binding 0, 1 and 2 (`t255`, `t254`, `u253`) inside the system set.
    pub system_offsets: [u64; 3],
    /// Immediate samplers in set 8.
    pub immediates: u32,
}

/// A mapped host buffer with a device address.
pub struct HostBuf {
    gpu: Arc<PoolGpu>,
    /// The buffer.
    pub buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    ptr: *mut u8,
    /// Size in bytes.
    pub size: u64,
    /// The device address.
    pub address: u64,
}

// SAFETY: the mapping is plain memory; callers synchronise reads and writes themselves.
unsafe impl Send for HostBuf {}
// SAFETY: as above.
unsafe impl Sync for HostBuf {}

impl HostBuf {
    /// The bytes. The caller must not read while the GPU may be writing.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `ptr` maps `size` bytes for the life of the object.
        unsafe { std::slice::from_raw_parts(self.ptr, self.size as usize) }
    }

    /// The bytes for writing, through a shared reference: the caller guarantees that nothing else reads
    /// or writes the same bytes at the same time and that the GPU is not using them.
    #[allow(clippy::mut_from_ref)]
    pub fn bytes_mut_unchecked(&self) -> &mut [u8] {
        // SAFETY: the mapping covers `size` bytes; exclusivity is the caller's duty (see above).
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.size as usize) }
    }
}

impl Drop for HostBuf {
    fn drop(&mut self) {
        // SAFETY: made by `host_buffer`; every use waits for its fence before the owner drops it.
        crate::memprobe::host_buf_freed(self.size);
        unsafe {
            self.gpu.device.unmap_memory(self.memory);
            self.gpu.device.destroy_buffer(self.buffer, None);
            self.gpu.device.free_memory(self.memory, None);
        }
    }
}

/// `TESSERA_DESC_BUF_VRAM=1` puts the resource and sampler descriptor buffers in video memory the CPU can
/// map (see [`RenderDevice::host_memory_type_for`]). Off by default until a replay and a live run measure it.
fn desc_buf_vram() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("TESSERA_DESC_BUF_VRAM").is_ok_and(|v| v == "1"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mirror matches the pool's struct: build a real pool `Gpu` and read its public fields through
    /// the mirror's layout.
    #[test]
    fn mirror_layout_matches_the_pools_gpu() {
        let real = match PoolGpu::new() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("SKIP mirror_layout_matches_the_pools_gpu: {e}");
                return;
            }
        };
        assert_eq!(std::mem::size_of::<GpuMirror>(), std::mem::size_of::<PoolGpu>());
        // SAFETY: both structs list the same field types in the same order; only fields that are plain
        // values or handles are read, and the reference does not outlive `real`.
        let view: &GpuMirror = unsafe { &*(Arc::as_ptr(&real).cast::<GpuMirror>()) };
        assert_eq!(view.device.handle(), real.device.handle());
        assert_eq!(view.instance.handle(), real.instance.handle());
        assert_eq!(view.physical, real.physical);
        assert_eq!((view.queue_family, view.max_allocation, view.sparse, view.dynamic_rendering), (real.queue_family, real.max_allocation, real.sparse, real.dynamic_rendering));
        assert_eq!(view.buffer_device_address, real.buffer_device_address);
        assert_eq!((view.timestamp_bits, view.timestamp_period), (real.timestamp_bits, real.timestamp_period));
        assert_eq!(view.device_name, real.device_name);
        // The view and the real struct share one mutex: read through one guard at a time.
        let q1 = *view.queue.lock().unwrap();
        let q2 = *real.lock_queue();
        assert_eq!(q1, q2);
    }

    #[test]
    fn the_shared_device_has_the_features_and_serves_the_pool() {
        let gpu = match create_shared_gpu() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("SKIP the_shared_device_has_the_features_and_serves_the_pool: {e}");
                return;
            }
        };
        let rd = RenderDevice::new(gpu.clone());
        let l = rd.layout(0).expect("layout");
        assert!(l.stride >= rd.sizes.sampled_image as u64);
        assert!(gpu.sparse);
        let pool = tessera_pool::Pool::with_gpu(gpu, &tessera_pool::PoolConfig { s_bytes: 1 << 20, ..Default::default() }).expect("pool on the shared device");
        let run = pool.alloc_pages(tessera_proto::PageClass::S, 2).expect("pages");
        assert_eq!(run.count, 2);
    }
}

