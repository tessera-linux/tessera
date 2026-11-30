//! The Vulkan device the pool lives on, plus two small helpers (a host-visible buffer and a one-shot
//! submission) used by tests and diagnostics.
//!
//! One device serves the pool and, through [`crate::Pool::gpu`], the renderer, so buffers bound to the
//! pool's memory can be used in the renderer's command buffers without sharing across devices.

use crate::PoolError;
use ash::{Device, Entry, Instance, khr, vk};
use std::ffi::CStr;
use std::sync::{Arc, Mutex};

/// The extensions the pool needs on the device.
const REQUIRED_EXTENSIONS: [&CStr; 2] = [c"VK_KHR_external_memory_fd", c"VK_EXT_external_memory_dma_buf"];

/// What `vkGetPhysicalDeviceExternalBufferProperties` says about dma-buf export for one buffer
/// configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalSupport {
    /// The handle type is exportable and the buffer's memory may be allocated with it.
    pub exportable: bool,
    /// Memory for such a buffer must be a dedicated allocation of that one buffer (so it cannot be
    /// shared by other buffers or bound to a sparse buffer).
    pub dedicated_only: bool,
}

impl ExternalSupport {
    /// True when memory made for the plain chunk buffers can also be bound to a buffer of this
    /// configuration.
    pub fn shareable(&self) -> bool {
        self.exportable && !self.dedicated_only
    }
}

/// Reads the two flags the pool needs out of the driver's answer. Separate from the query so a test
/// can feed it made-up answers.
pub fn judge_external(p: &vk::ExternalMemoryProperties) -> ExternalSupport {
    ExternalSupport {
        exportable: p.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE) && p.compatible_handle_types.contains(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT),
        dedicated_only: p.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::DEDICATED_ONLY),
    }
}

/// A Vulkan instance, a physical device, a logical device and one queue.
pub struct Gpu {
    // Keeps the loader library alive for as long as the instance exists.
    _entry: Entry,
    /// The instance.
    pub instance: Instance,
    /// The physical device the pool allocates on.
    pub physical: vk::PhysicalDevice,
    /// The logical device.
    pub device: Device,
    /// The queue family of [`Gpu::queue`]; it supports graphics, compute and transfer.
    pub queue_family: u32,
    /// What memory the device offers.
    pub memory_props: vk::PhysicalDeviceMemoryProperties,
    /// The device's name as the driver reports it.
    pub device_name: String,
    /// The largest single memory allocation the device allows, in bytes.
    pub max_allocation: u64,
    /// True when the queue can bind sparse memory and the sparse buffer features are enabled.
    pub sparse: bool,
    /// True when dynamic rendering is enabled on the device.
    pub dynamic_rendering: bool,
    /// True when the `bufferDeviceAddress` feature is enabled on the device. The pool then gives its
    /// buffers `SHADER_DEVICE_ADDRESS` usage and allocates its memory with the device-address flag
    /// (`VUID-vkBindBufferMemory-bufferDeviceAddress-03339`).
    pub buffer_device_address: bool,
    /// Valid bits of a timestamp written on the queue (0 means timestamps are not supported).
    pub timestamp_bits: u32,
    /// Nanoseconds per timestamp tick.
    pub timestamp_period: f32,
    /// The queue family of a sparse-binding-only queue, if the driver has one and `TESSERA_NO_BIND_QUEUE`
    /// is not set. On RADV (Mesa 26.2.5) `vkQueueBindSparse` on such a queue returns at once and the
    /// driver's submission thread does the work; on a graphics queue the call does the work itself.
    pub bind_family: Option<u32>,
    queue: Mutex<vk::Queue>,
    bind_queue: Option<Mutex<vk::Queue>>,
    fd_ext: khr::external_memory_fd::Device,
}

impl Gpu {
    /// Creates an instance and a device. The device is the first discrete GPU, or the first GPU if
    /// there is none; `TESSERA_VK_DEVICE=<index>` picks another by its position in the list.
    pub fn new() -> Result<Arc<Gpu>, PoolError> {
        // SAFETY: loading the Vulkan loader library runs its initialisers; nothing else in this
        // process depends on them.
        let entry = unsafe { Entry::load() }.map_err(|e| PoolError::NoVulkan(format!("loader: {e}")))?;
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let ici = vk::InstanceCreateInfo::default().application_info(&app);
        // SAFETY: `ici` and what it points to outlive the call.
        let instance = unsafe { entry.create_instance(&ici, None) }
            .map_err(|e| PoolError::NoVulkan(format!("vkCreateInstance: {e}")))?;
        match Self::finish(entry.clone(), instance.clone()) {
            Ok(g) => Ok(Arc::new(g)),
            Err(e) => {
                // SAFETY: no child object of the instance exists on this path.
                unsafe { instance.destroy_instance(None) };
                Err(e)
            }
        }
    }

    fn finish(entry: Entry, instance: Instance) -> Result<Gpu, PoolError> {
        // SAFETY: `instance` is a live instance; every call below passes values it returned.
        unsafe {
            let devices = instance
                .enumerate_physical_devices()
                .map_err(|e| PoolError::NoVulkan(format!("enumerate devices: {e}")))?;
            if devices.is_empty() {
                return Err(PoolError::NoVulkan("no Vulkan device".into()));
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

            let have = instance
                .enumerate_device_extension_properties(physical)
                .map_err(|e| PoolError::NoVulkan(format!("enumerate extensions: {e}")))?;
            for need in REQUIRED_EXTENSIONS {
                if !have.iter().any(|x| x.extension_name_as_c_str().is_ok_and(|n| n == need)) {
                    return Err(PoolError::NoVulkan(format!("{device_name}: missing {}", need.to_string_lossy())));
                }
            }

            let families = instance.get_physical_device_queue_family_properties(physical);
            let gc = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
            let queue_family = families
                .iter()
                .position(|f| f.queue_flags.contains(gc | vk::QueueFlags::SPARSE_BINDING))
                .or_else(|| families.iter().position(|f| f.queue_flags.contains(gc)))
                .ok_or_else(|| PoolError::NoVulkan(format!("{device_name}: no graphics queue")))? as u32;
            let family_props = families[queue_family as usize];
            let supported = instance.get_physical_device_features(physical);
            let sparse = family_props.queue_flags.contains(vk::QueueFlags::SPARSE_BINDING)
                && supported.sparse_binding == vk::TRUE
                && supported.sparse_residency_buffer == vk::TRUE
                && supported.sparse_residency_aliased == vk::TRUE;
            let mut supported13 = vk::PhysicalDeviceVulkan13Features::default();
            let mut sup2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut supported13);
            instance.get_physical_device_features2(physical, &mut sup2);
            let dynamic_rendering = supported13.dynamic_rendering == vk::TRUE;
            let mut supported12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut sup2b = vk::PhysicalDeviceFeatures2::default().push_next(&mut supported12);
            instance.get_physical_device_features2(physical, &mut sup2b);
            let buffer_device_address = supported12.buffer_device_address == vk::TRUE;

            let prio = [1.0f32];
            // A family that can only bind sparse memory (no graphics, compute or transfer).
            let bind_family = if sparse && std::env::var_os("TESSERA_NO_BIND_QUEUE").is_none() {
                let any = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE | vk::QueueFlags::TRANSFER;
                families
                    .iter()
                    .position(|f| f.queue_flags.contains(vk::QueueFlags::SPARSE_BINDING) && !f.queue_flags.intersects(any))
                    .map(|i| i as u32)
                    .filter(|&i| i != queue_family)
            } else {
                None
            };
            let mut qci = vec![vk::DeviceQueueCreateInfo::default().queue_family_index(queue_family).queue_priorities(&prio)];
            if let Some(f) = bind_family {
                qci.push(vk::DeviceQueueCreateInfo::default().queue_family_index(f).queue_priorities(&prio));
            }
            let exts: Vec<*const std::ffi::c_char> = REQUIRED_EXTENSIONS.iter().map(|c| c.as_ptr()).collect();
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(dynamic_rendering);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default().buffer_device_address(buffer_device_address);
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f13).push_next(&mut f12);
            f2.features.sparse_binding = sparse as u32;
            f2.features.sparse_residency_buffer = sparse as u32;
            f2.features.sparse_residency_aliased = sparse as u32;
            let dci = vk::DeviceCreateInfo::default().queue_create_infos(&qci).enabled_extension_names(&exts).push_next(&mut f2);
            let device = instance
                .create_device(physical, &dci, None)
                .map_err(|e| PoolError::NoVulkan(format!("vkCreateDevice: {e}")))?;
            let queue = device.get_device_queue(queue_family, 0);
            let bind_queue = bind_family.map(|f| Mutex::new(device.get_device_queue(f, 0)));

            let mut m3 = vk::PhysicalDeviceMaintenance3Properties::default();
            let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut m3);
            instance.get_physical_device_properties2(physical, &mut p2);

            Ok(Gpu {
                memory_props: instance.get_physical_device_memory_properties(physical),
                fd_ext: khr::external_memory_fd::Device::new(&instance, &device),
                _entry: entry,
                instance,
                physical,
                device,
                queue_family,
                device_name,
                max_allocation: m3.max_memory_allocation_size,
                sparse,
                dynamic_rendering,
                buffer_device_address,
                timestamp_bits: family_props.timestamp_valid_bits,
                timestamp_period: props.limits.timestamp_period,
                bind_family,
                queue: Mutex::new(queue),
                bind_queue,
            })
        }
    }

    /// The index of a memory type that is allowed by `type_bits`, has every flag of `want` and none of
    /// `not`.
    pub fn find_memory_type(&self, type_bits: u32, want: vk::MemoryPropertyFlags, not: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.memory_props.memory_type_count).find(|&i| {
            let f = self.memory_props.memory_types[i as usize].property_flags;
            type_bits & (1 << i) != 0 && f.contains(want) && !f.intersects(not)
        })
    }

    /// Asks the driver what it offers for a buffer created with `flags` and `usage` whose memory is
    /// exported as a dma-buf (`vkGetPhysicalDeviceExternalBufferProperties`). The answer is for exactly
    /// these flags and this usage: a sparse buffer with other usage can differ.
    pub fn external_buffer_support(&self, flags: vk::BufferCreateFlags, usage: vk::BufferUsageFlags) -> ExternalSupport {
        let info = vk::PhysicalDeviceExternalBufferInfo::default().flags(flags).usage(usage).handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut out = vk::ExternalBufferProperties::default();
        // SAFETY: `physical` belongs to `instance`; both structures outlive the call.
        unsafe { self.instance.get_physical_device_external_buffer_properties(self.physical, &info, &mut out) };
        judge_external(&out.external_memory_properties)
    }

    /// Exports `memory` as a dma-buf file descriptor. The caller owns the descriptor.
    ///
    /// # Safety
    /// `memory` must be a live allocation of this device made with dma-buf export enabled.
    pub unsafe fn export_dma_buf(&self, memory: vk::DeviceMemory) -> Result<std::os::fd::OwnedFd, vk::Result> {
        use std::os::fd::FromRawFd;
        let info = vk::MemoryGetFdInfoKHR::default().memory(memory).handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        // SAFETY: the caller guarantees `memory`; the call returns a new descriptor that nothing else owns.
        let fd = unsafe { self.fd_ext.get_memory_fd(&info) }?;
        // SAFETY: `fd` is a fresh descriptor returned by the driver.
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
    }

    /// Records a command buffer with `record`, submits it on the device's queue and waits for it.
    /// Meant for tests and diagnostics: it makes a command pool and a fence on every call.
    pub fn one_shot(&self, record: impl FnOnce(&Device, vk::CommandBuffer)) -> Result<(), PoolError> {
        self.one_shot_waiting(&[], record)
    }

    /// Locks the device's queue. Anything that submits or binds sparse memory holds this guard.
    pub fn lock_queue(&self) -> std::sync::MutexGuard<'_, vk::Queue> {
        self.queue.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Locks the queue that sparse binds go to: the sparse-binding-only queue when the device has one
    /// ([`Gpu::bind_family`]), otherwise the device's queue (the same lock as [`Gpu::lock_queue`]).
    pub fn lock_bind_queue(&self) -> std::sync::MutexGuard<'_, vk::Queue> {
        match &self.bind_queue {
            Some(q) => q.lock().unwrap_or_else(|p| p.into_inner()),
            None => self.lock_queue(),
        }
    }

    /// Like [`Gpu::one_shot`], but the submission first waits on the binary semaphores `waits` (at
    /// all commands). Each semaphore is unsignalled again when the call returns.
    pub fn one_shot_waiting(&self, waits: &[vk::Semaphore], record: impl FnOnce(&Device, vk::CommandBuffer)) -> Result<(), PoolError> {
        let dev = &self.device;
        // SAFETY: every handle used below is created here from `dev` and destroyed before return; the
        // queue is used under its lock.
        unsafe {
            let pool = dev
                .create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(self.queue_family), None)
                .map_err(|e| PoolError::Vulkan("vkCreateCommandPool", e))?;
            let result = (|| {
                let cb = dev
                    .allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(pool)
                            .level(vk::CommandBufferLevel::PRIMARY)
                            .command_buffer_count(1),
                    )
                    .map_err(|e| PoolError::Vulkan("vkAllocateCommandBuffers", e))?[0];
                dev.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| PoolError::Vulkan("vkBeginCommandBuffer", e))?;
                record(dev, cb);
                dev.end_command_buffer(cb).map_err(|e| PoolError::Vulkan("vkEndCommandBuffer", e))?;
                let fence = dev
                    .create_fence(&vk::FenceCreateInfo::default(), None)
                    .map_err(|e| PoolError::Vulkan("vkCreateFence", e))?;
                let cbs = [cb];
                let stages = vec![vk::PipelineStageFlags::ALL_COMMANDS; waits.len()];
                let submit = [vk::SubmitInfo::default().command_buffers(&cbs).wait_semaphores(waits).wait_dst_stage_mask(&stages)];
                let r = {
                    let q = self.lock_queue();
                    dev.queue_submit(*q, &submit, fence)
                }
                .and_then(|()| dev.wait_for_fences(&[fence], true, u64::MAX))
                .map_err(|e| PoolError::Vulkan("submit and wait", e));
                dev.destroy_fence(fence, None);
                r
            })();
            dev.destroy_command_pool(pool, None);
            result
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: the pool and any HostBuffer hold an `Arc<Gpu>`, so by now every object made from
        // this device has been destroyed.
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// A buffer in host-visible, host-coherent memory, mapped for the life of the object. Used to feed
/// the GPU from the CPU and to read results back.
pub struct HostBuffer {
    gpu: Arc<Gpu>,
    /// The buffer; it can be a source and a destination of copies.
    pub buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    ptr: *mut u8,
    len: usize,
}

// SAFETY: the mapping is plain memory and the Vulkan handles are only used through `&self` methods
// that do not mutate Vulkan state.
unsafe impl Send for HostBuffer {}
// SAFETY: as above; access to the bytes goes through slices the caller synchronises.
unsafe impl Sync for HostBuffer {}

impl HostBuffer {
    /// Creates a buffer of `len` bytes.
    pub fn new(gpu: &Arc<Gpu>, len: usize) -> Result<HostBuffer, PoolError> {
        let dev = &gpu.device;
        // SAFETY: standard buffer creation; every handle is destroyed on the error paths.
        unsafe {
            let bci = vk::BufferCreateInfo::default()
                .size(len as u64)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            let buffer = dev.create_buffer(&bci, None).map_err(|e| PoolError::Vulkan("vkCreateBuffer", e))?;
            let req = dev.get_buffer_memory_requirements(buffer);
            let coherent = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let ty = gpu
                .find_memory_type(req.memory_type_bits, coherent | vk::MemoryPropertyFlags::HOST_CACHED, vk::MemoryPropertyFlags::empty())
                .or_else(|| gpu.find_memory_type(req.memory_type_bits, coherent, vk::MemoryPropertyFlags::empty()));
            let Some(ty) = ty else {
                dev.destroy_buffer(buffer, None);
                return Err(PoolError::NoHostMemory);
            };
            let memory = match dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None) {
                Ok(m) => m,
                Err(e) => {
                    dev.destroy_buffer(buffer, None);
                    return Err(PoolError::Vulkan("vkAllocateMemory (host buffer)", e));
                }
            };
            let bound = dev.bind_buffer_memory(buffer, memory, 0).and_then(|()| dev.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()));
            match bound {
                Ok(ptr) => Ok(HostBuffer { gpu: gpu.clone(), buffer, memory, ptr: ptr.cast(), len }),
                Err(e) => {
                    dev.free_memory(memory, None);
                    dev.destroy_buffer(buffer, None);
                    Err(PoolError::Vulkan("bind or map host buffer", e))
                }
            }
        }
    }

    /// The size in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// True when the buffer is empty (never, in practice).
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes. The caller must not read while the GPU may be writing.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `ptr` maps `len` bytes for as long as `self` lives.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// The bytes, for writing. The caller must not write while the GPU may be reading.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `bytes`, and `&mut self` makes this the only Rust reference.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for HostBuffer {
    fn drop(&mut self) {
        // SAFETY: the buffer and memory were made by `new` and no submission that uses them is
        // pending (every use in this crate waits for its fence).
        unsafe {
            self.gpu.device.unmap_memory(self.memory);
            self.gpu.device.destroy_buffer(self.buffer, None);
            self.gpu.device.free_memory(self.memory, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(features: vk::ExternalMemoryFeatureFlags, compatible: vk::ExternalMemoryHandleTypeFlags) -> vk::ExternalMemoryProperties {
        vk::ExternalMemoryProperties { external_memory_features: features, export_from_imported_handle_types: vk::ExternalMemoryHandleTypeFlags::empty(), compatible_handle_types: compatible }
    }

    #[test]
    fn external_answers_are_read_as_the_pool_needs_them() {
        let dma = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
        let ok = judge_external(&props(vk::ExternalMemoryFeatureFlags::EXPORTABLE | vk::ExternalMemoryFeatureFlags::IMPORTABLE, dma));
        assert_eq!(ok, ExternalSupport { exportable: true, dedicated_only: false });
        assert!(ok.shareable());
        let dedicated = judge_external(&props(vk::ExternalMemoryFeatureFlags::EXPORTABLE | vk::ExternalMemoryFeatureFlags::DEDICATED_ONLY, dma));
        assert!(dedicated.exportable && dedicated.dedicated_only && !dedicated.shareable());
        let import_only = judge_external(&props(vk::ExternalMemoryFeatureFlags::IMPORTABLE, dma));
        assert!(!import_only.exportable && !import_only.shareable());
        // Exportable, but the answer does not list dma-buf as a compatible type: not usable for the pool.
        let other = judge_external(&props(vk::ExternalMemoryFeatureFlags::EXPORTABLE, vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD));
        assert!(!other.exportable);
        assert!(!judge_external(&props(vk::ExternalMemoryFeatureFlags::empty(), vk::ExternalMemoryHandleTypeFlags::empty())).shareable());
    }
}
