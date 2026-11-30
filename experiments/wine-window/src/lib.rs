//! wine-window: a Wine unix library that owns a native Wayland window and a Vulkan swapchain on a thread
//! of its own. Experiment for step 4/8 of docs/research/15-m4-plan.md; see docs/research/22-wine-window.md.
//!
//! Entries (called from the PE side through `__wine_unix_call_dispatcher(handle, code, args)`):
//!   0 smoke   : open a window, present `frames` clear-colour frames, tear down, return (all on a thread
//!               of its own; the caller waits for it)
//!   1 create  : open a window that lives until `destroy`; source size fixed at creation
//!   2 present : hand over one RGBA8 frame (copied into one of two host-visible staging buffers)
//!   3 state   : closed / current window size / counters
//!   4 destroy : stop the thread, tear down, return frame timing statistics
use ash::{khr, vk, Entry};
use std::collections::HashMap;
use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

macro_rules! log {
    ($($a:tt)*) => {{ eprintln!("[wine_window] {}", format!($($a)*)); }};
}

// ---------------------------------------------------------------- Wayland side

#[derive(Default)]
struct App {
    compositor: Option<wl_compositor::WlCompositor>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    configured: bool,
    closed: bool,
    want_w: u32,
    want_h: u32,
}
impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(s: &mut Self, r: &wl_registry::WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, q: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = e {
            match interface.as_str() {
                "wl_compositor" => s.compositor = Some(r.bind(name, version.min(4), q, ())),
                "xdg_wm_base" => s.wm = Some(r.bind(name, version.min(2), q, ())),
                _ => {}
            }
        }
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for App {
    fn event(_: &mut Self, w: &xdg_wm_base::XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            w.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for App {
    fn event(s: &mut Self, x: &xdg_surface::XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = e {
            x.ack_configure(serial);
            s.configured = true;
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for App {
    fn event(s: &mut Self, _: &xdg_toplevel::XdgToplevel, e: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            xdg_toplevel::Event::Close => s.closed = true,
            xdg_toplevel::Event::Configure { width, height, .. } => {
                if width > 0 && height > 0 {
                    s.want_w = width as u32;
                    s.want_h = height as u32;
                }
            }
            _ => {}
        }
    }
}
delegate_noop!(App: wl_compositor::WlCompositor);
delegate_noop!(App: wl_surface::WlSurface);

/// Reads whatever the compositor sent (non-blocking: libwayland reads with MSG_DONTWAIT) and dispatches it.
fn pump(queue: &mut EventQueue<App>, app: &mut App) {
    let _ = queue.flush();
    if let Some(g) = queue.prepare_read() {
        let _ = g.read();
    }
    let _ = queue.dispatch_pending(app);
}

// ---------------------------------------------------------------- shared state

#[derive(Clone, Copy, PartialEq)]
enum SlotState {
    Free,
    Filling,
    Ready,
    Uploading,
}
struct SendPtr(*mut u8);
unsafe impl Send for SendPtr {}
unsafe impl Sync for SendPtr {}

struct Slots {
    state: [SlotState; 2],
    ptr: [SendPtr; 2],
    latest: Option<usize>,
}

struct Shared {
    stop: AtomicBool,
    closed: AtomicBool,
    cur_w: AtomicU32,
    cur_h: AtomicU32,
    presented: AtomicU64,
    uploads: AtomicU64,
    dropped: AtomicU64,
    resizes: AtomicU32,
    src_w: u32,
    src_h: u32,
    slots: Mutex<Slots>,
}

#[derive(Default, Clone)]
struct Stats {
    frames: u64,
    mean_ms: f64,
    max_ms: f64,
    min_ms: f64,
    info: String,
}

struct Window {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<Stats>>,
}

// ---------------------------------------------------------------- Vulkan side

enum Target<'a> {
    Wl(&'a Connection, &'a wl_surface::WlSurface),
    X(*mut c_void, u64),
}

struct Gfx {
    entry: Entry,
    inst: ash::Instance,
    surf_ext: khr::surface::Instance,
    phys: vk::PhysicalDevice,
    dev: ash::Device,
    qfam: u32,
    queue: vk::Queue,
    sc_ext: khr::swapchain::Device,
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    extent: vk::Extent2D,
    format: vk::SurfaceFormatKHR,
    mode: vk::PresentModeKHR,
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    acquire_sem: vk::Semaphore,
    render_sems: Vec<vk::Semaphore>,
    fence: vk::Fence,
    // source image and staging buffers (live mode only)
    src_image: vk::Image,
    src_mem: vk::DeviceMemory,
    bufs: [vk::Buffer; 2],
    bufs_mem: [vk::DeviceMemory; 2],
    src_ready: bool,
    info: String,
}

fn mem_type(inst: &ash::Instance, phys: vk::PhysicalDevice, bits: u32, want: vk::MemoryPropertyFlags) -> u32 {
    let p = unsafe { inst.get_physical_device_memory_properties(phys) };
    (0..p.memory_type_count)
        .find(|&i| bits & (1 << i) != 0 && p.memory_types[i as usize].property_flags.contains(want))
        .expect("no memory type")
}

impl Gfx {
    unsafe fn new(target: Target, src: Option<(u32, u32)>) -> Result<(Gfx, [SendPtr; 2]), String> {
        let entry = Entry::load().map_err(|e| format!("load libvulkan: {e}"))?;
        let exts = [khr::surface::NAME.as_ptr(), match target { Target::Wl(..) => khr::wayland_surface::NAME.as_ptr(), Target::X(..) => khr::xlib_surface::NAME.as_ptr() }];
        let app_info = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let inst = entry
            .create_instance(&vk::InstanceCreateInfo::default().application_info(&app_info).enabled_extension_names(&exts), None)
            .map_err(|e| format!("vkCreateInstance: {e}"))?;
        let surf_ext = khr::surface::Instance::new(&entry, &inst);
        let vk_surface = match target {
            Target::Wl(conn, surface) => khr::wayland_surface::Instance::new(&entry, &inst)
                .create_wayland_surface(
                    &vk::WaylandSurfaceCreateInfoKHR::default()
                        .display(conn.backend().display_ptr() as *mut c_void)
                        .surface(surface.id().as_ptr() as *mut c_void),
                    None,
                )
                .map_err(|e| format!("vkCreateWaylandSurfaceKHR: {e}"))?,
            Target::X(dpy, win) => khr::xlib_surface::Instance::new(&entry, &inst)
                .create_xlib_surface(&vk::XlibSurfaceCreateInfoKHR::default().dpy(dpy as *mut _).window(win), None)
                .map_err(|e| format!("vkCreateXlibSurfaceKHR: {e}"))?,
        };
        // Prefer a discrete GPU whose queue family 0 can present.
        let mut best = None;
        for p in inst.enumerate_physical_devices().map_err(|e| e.to_string())? {
            let props = inst.get_physical_device_properties(p);
            let ok = surf_ext.get_physical_device_surface_support(p, 0, vk_surface).unwrap_or(false);
            if ok && (best.is_none() || props.device_type == vk::PhysicalDeviceType::DISCRETE_GPU) {
                best = Some((p, props));
            }
        }
        let (phys, props) = best.ok_or("no physical device can present to the Wayland surface")?;
        let name = CStr::from_ptr(props.device_name.as_ptr()).to_string_lossy().into_owned();
        let prio = [1.0f32];
        let q = [vk::DeviceQueueCreateInfo::default().queue_family_index(0).queue_priorities(&prio)];
        let dexts = [khr::swapchain::NAME.as_ptr()];
        let dev = inst
            .create_device(phys, &vk::DeviceCreateInfo::default().queue_create_infos(&q).enabled_extension_names(&dexts), None)
            .map_err(|e| format!("vkCreateDevice: {e}"))?;
        let queue = dev.get_device_queue(0, 0);
        let sc_ext = khr::swapchain::Device::new(&inst, &dev);
        let fmts = surf_ext.get_physical_device_surface_formats(phys, vk_surface).map_err(|e| e.to_string())?;
        let modes = surf_ext.get_physical_device_surface_present_modes(phys, vk_surface).map_err(|e| e.to_string())?;
        // UNORM keeps the bytes as they are; an sRGB format would re-encode them.
        let format = *fmts
            .iter()
            .find(|f| f.format == vk::Format::B8G8R8A8_UNORM)
            .or_else(|| fmts.iter().find(|f| f.format == vk::Format::R8G8B8A8_UNORM))
            .unwrap_or(&fmts[0]);
        let mode = vk::PresentModeKHR::FIFO; // the only mode the spec guarantees; vsync
        let pool = dev
            .create_command_pool(&vk::CommandPoolCreateInfo::default().flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None)
            .map_err(|e| e.to_string())?;
        let cmd = dev
            .allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1))
            .map_err(|e| e.to_string())?[0];
        let acquire_sem = dev.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap();
        let fence = dev.create_fence(&vk::FenceCreateInfo::default(), None).unwrap();
        let mut uniq: Vec<vk::Format> = Vec::new();
        for f in &fmts {
            if !uniq.contains(&f.format) {
                uniq.push(f.format);
            }
        }
        let info = format!("device {name}; {} surface formats reported, {} distinct {uniq:?} (chose {:?}); present modes {modes:?} (chose {mode:?})", fmts.len(), uniq.len(), format.format);
        let mut g = Gfx {
            entry, inst, surf_ext, phys, dev, qfam: 0, queue, sc_ext, surface: vk_surface,
            swapchain: vk::SwapchainKHR::null(), images: vec![], extent: vk::Extent2D::default(), format, mode,
            pool, cmd, acquire_sem, render_sems: vec![], fence,
            src_image: vk::Image::null(), src_mem: vk::DeviceMemory::null(),
            bufs: [vk::Buffer::null(); 2], bufs_mem: [vk::DeviceMemory::null(); 2], src_ready: false, info,
        };
        let mut ptrs = [SendPtr(std::ptr::null_mut()), SendPtr(std::ptr::null_mut())];
        if let Some((w, h)) = src {
            let bytes = (w as u64) * (h as u64) * 4;
            g.src_image = g.dev.create_image(
                &vk::ImageCreateInfo::default().image_type(vk::ImageType::TYPE_2D).format(vk::Format::R8G8B8A8_UNORM)
                    .extent(vk::Extent3D { width: w, height: h, depth: 1 }).mip_levels(1).array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1).tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC)
                    .initial_layout(vk::ImageLayout::UNDEFINED), None).map_err(|e| e.to_string())?;
            let req = g.dev.get_image_memory_requirements(g.src_image);
            g.src_mem = g.dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size)
                .memory_type_index(mem_type(&g.inst, phys, req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)), None).map_err(|e| e.to_string())?;
            g.dev.bind_image_memory(g.src_image, g.src_mem, 0).map_err(|e| e.to_string())?;
            for i in 0..2 {
                g.bufs[i] = g.dev.create_buffer(&vk::BufferCreateInfo::default().size(bytes).usage(vk::BufferUsageFlags::TRANSFER_SRC), None).map_err(|e| e.to_string())?;
                let req = g.dev.get_buffer_memory_requirements(g.bufs[i]);
                g.bufs_mem[i] = g.dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size)
                    .memory_type_index(mem_type(&g.inst, phys, req.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT)), None).map_err(|e| e.to_string())?;
                g.dev.bind_buffer_memory(g.bufs[i], g.bufs_mem[i], 0).map_err(|e| e.to_string())?;
                ptrs[i] = SendPtr(g.dev.map_memory(g.bufs_mem[i], 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(|e| e.to_string())? as *mut u8);
            }
        }
        Ok((g, ptrs))
    }

    /// (Re)creates the swapchain at `want`. Waits for the device first.
    unsafe fn make_swapchain(&mut self, want: (u32, u32)) -> Result<(), String> {
        let _ = self.dev.device_wait_idle();
        let caps = self.surf_ext.get_physical_device_surface_capabilities(self.phys, self.surface).map_err(|e| e.to_string())?;
        let extent = if caps.current_extent.width == u32::MAX {
            vk::Extent2D {
                width: want.0.clamp(caps.min_image_extent.width.max(1), caps.max_image_extent.width),
                height: want.1.clamp(caps.min_image_extent.height.max(1), caps.max_image_extent.height),
            }
        } else {
            caps.current_extent
        };
        let old = self.swapchain;
        let sc = self.sc_ext.create_swapchain(
            &vk::SwapchainCreateInfoKHR::default().surface(self.surface).min_image_count(caps.min_image_count.max(3))
                .image_format(self.format.format).image_color_space(self.format.color_space).image_extent(extent)
                .image_array_layers(1).image_usage(vk::ImageUsageFlags::TRANSFER_DST).pre_transform(caps.current_transform)
                .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE).present_mode(self.mode).clipped(true).old_swapchain(old),
            None).map_err(|e| format!("vkCreateSwapchainKHR {}x{}: {e}", extent.width, extent.height))?;
        if old != vk::SwapchainKHR::null() {
            self.sc_ext.destroy_swapchain(old, None);
        }
        for s in self.render_sems.drain(..) {
            self.dev.destroy_semaphore(s, None);
        }
        self.swapchain = sc;
        self.images = self.sc_ext.get_swapchain_images(sc).map_err(|e| e.to_string())?;
        self.render_sems = self.images.iter().map(|_| self.dev.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap()).collect();
        self.extent = extent;
        Ok(())
    }

    unsafe fn range() -> vk::ImageSubresourceRange {
        vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1)
    }
    unsafe fn barrier(&self, img: vk::Image, old: vk::ImageLayout, new: vk::ImageLayout, src: (vk::PipelineStageFlags, vk::AccessFlags), dst: (vk::PipelineStageFlags, vk::AccessFlags)) {
        let b = vk::ImageMemoryBarrier::default().old_layout(old).new_layout(new).src_access_mask(src.1).dst_access_mask(dst.1)
            .image(img).subresource_range(Self::range())
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED).dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
        self.dev.cmd_pipeline_barrier(self.cmd, src.0, dst.0, vk::DependencyFlags::empty(), &[], &[], &[b]);
    }

    /// Acquires an image, lets `draw` record into it (image arrives in TRANSFER_DST_OPTIMAL, must be left
    /// there), presents. Returns Ok(true) if the swapchain must be recreated.
    unsafe fn frame(&mut self, draw: &mut dyn FnMut(&Gfx, vk::Image, vk::Extent2D)) -> Result<bool, String> {
        let (idx, sub) = match self.sc_ext.acquire_next_image(self.swapchain, 500_000_000, self.acquire_sem, vk::Fence::null()) {
            Ok(v) => v,
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(true),
            Err(vk::Result::TIMEOUT) | Err(vk::Result::NOT_READY) => return Ok(false),
            Err(e) => return Err(format!("acquire: {e}")),
        };
        let img = self.images[idx as usize];
        self.dev.begin_command_buffer(self.cmd, &vk::CommandBufferBeginInfo::default()).unwrap();
        let t = (vk::PipelineStageFlags::TRANSFER, vk::AccessFlags::TRANSFER_WRITE);
        self.barrier(img, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, (vk::PipelineStageFlags::TOP_OF_PIPE, vk::AccessFlags::empty()), t);
        draw(self, img, self.extent);
        self.barrier(img, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::PRESENT_SRC_KHR, t, (vk::PipelineStageFlags::BOTTOM_OF_PIPE, vk::AccessFlags::empty()));
        self.dev.end_command_buffer(self.cmd).unwrap();
        let waits = [self.acquire_sem];
        let stages = [vk::PipelineStageFlags::TRANSFER];
        let sigs = [self.render_sems[idx as usize]];
        let cmds = [self.cmd];
        self.dev.queue_submit(self.queue, &[vk::SubmitInfo::default().wait_semaphores(&waits).wait_dst_stage_mask(&stages).command_buffers(&cmds).signal_semaphores(&sigs)], self.fence)
            .map_err(|e| format!("submit: {e}"))?;
        let chains = [self.swapchain];
        let idxs = [idx];
        let pres = self.sc_ext.queue_present(self.queue, &vk::PresentInfoKHR::default().wait_semaphores(&sigs).swapchains(&chains).image_indices(&idxs));
        self.dev.wait_for_fences(&[self.fence], true, u64::MAX).unwrap();
        self.dev.reset_fences(&[self.fence]).unwrap();
        match pres {
            Ok(sub2) => Ok(sub || sub2),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(true),
            Err(e) => Err(format!("present: {e}")),
        }
    }

    /// Records: letterboxed blit of the source image (TRANSFER_SRC_OPTIMAL) into `dst` (TRANSFER_DST_OPTIMAL).
    unsafe fn blit_letterboxed(&self, dst: vk::Image, dst_ext: vk::Extent2D, src_w: u32, src_h: u32) {
        let sc = (dst_ext.width as f64 / src_w as f64).min(dst_ext.height as f64 / src_h as f64);
        let (w, h) = (((src_w as f64 * sc).round() as i32).max(1), ((src_h as f64 * sc).round() as i32).max(1));
        let (x0, y0) = ((dst_ext.width as i32 - w) / 2, (dst_ext.height as i32 - h) / 2);
        if w != dst_ext.width as i32 || h != dst_ext.height as i32 {
            self.dev.cmd_clear_color_image(self.cmd, dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] }, &[Self::range()]);
            let m = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
            self.dev.cmd_pipeline_barrier(self.cmd, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[m], &[], &[]);
        }
        let l = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let region = vk::ImageBlit::default().src_subresource(l).dst_subresource(l)
            .src_offsets([vk::Offset3D { x: 0, y: 0, z: 0 }, vk::Offset3D { x: src_w as i32, y: src_h as i32, z: 1 }])
            .dst_offsets([vk::Offset3D { x: x0, y: y0, z: 0 }, vk::Offset3D { x: x0 + w, y: y0 + h, z: 1 }]);
        self.dev.cmd_blit_image(self.cmd, self.src_image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region], vk::Filter::LINEAR);
    }

    unsafe fn teardown(&mut self) {
        let _ = self.dev.device_wait_idle();
        for s in self.render_sems.drain(..) {
            self.dev.destroy_semaphore(s, None);
        }
        self.dev.destroy_semaphore(self.acquire_sem, None);
        self.dev.destroy_fence(self.fence, None);
        self.dev.destroy_command_pool(self.pool, None);
        for i in 0..2 {
            if self.bufs[i] != vk::Buffer::null() {
                self.dev.destroy_buffer(self.bufs[i], None);
                self.dev.free_memory(self.bufs_mem[i], None);
            }
        }
        if self.src_image != vk::Image::null() {
            self.dev.destroy_image(self.src_image, None);
            self.dev.free_memory(self.src_mem, None);
        }
        if self.swapchain != vk::SwapchainKHR::null() {
            self.sc_ext.destroy_swapchain(self.swapchain, None);
        }
        self.surf_ext.destroy_surface(self.surface, None);
        self.dev.destroy_device(None);
        self.inst.destroy_instance(None);
        let _ = &self.entry;
        let _ = self.qfam;
    }
}

// ---------------------------------------------------------------- window thread

enum Mode {
    Smoke { frames: u32 },
    Live,
}

fn summarize(times: &[f64]) -> (f64, f64, f64) {
    if times.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    (mean, times.iter().cloned().fold(0.0, f64::max), times.iter().cloned().fold(f64::MAX, f64::min))
}

fn window_thread(mode: Mode, title: String, w0: u32, h0: u32, shared: Arc<Shared>, ready: mpsc::Sender<Result<String, String>>) -> Stats {
    let live = matches!(mode, Mode::Live);
    let t0 = Instant::now();
    let setup = || -> Result<_, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("connect to the Wayland compositor: {e} (WAYLAND_DISPLAY={:?} XDG_RUNTIME_DIR={:?})", std::env::var("WAYLAND_DISPLAY"), std::env::var("XDG_RUNTIME_DIR")))?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut app = App::default();
        conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut app).map_err(|e| e.to_string())?;
        let comp = app.compositor.clone().ok_or("no wl_compositor")?;
        let wm = app.wm.clone().ok_or("no xdg_wm_base")?;
        let surface = comp.create_surface(&qh, ());
        let xs = wm.get_xdg_surface(&surface, &qh, ());
        let top = xs.get_toplevel(&qh, ());
        top.set_title(title.clone());
        top.set_app_id("tessera-wine-window".into());
        surface.commit();
        let t = Instant::now();
        while !app.configured {
            if t.elapsed() > Duration::from_secs(5) {
                return Err("no xdg configure within 5 s".into());
            }
            queue.blocking_dispatch(&mut app).map_err(|e| e.to_string())?;
        }
        Ok((conn, queue, app, surface, xs, top))
    };
    let (conn, mut queue, mut app, surface, _xs, top) = match setup() {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e));
            return Stats::default();
        }
    };
    let configured_after = t0.elapsed();
    let src = if live { Some((shared.src_w, shared.src_h)) } else { None };
    let (mut gfx, ptrs) = match unsafe { Gfx::new(Target::Wl(&conn, &surface), src) } {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e));
            return Stats::default();
        }
    };
    let mut want = (if app.want_w > 0 { app.want_w } else { w0 }, if app.want_h > 0 { app.want_h } else { h0 });
    if let Err(e) = unsafe { gfx.make_swapchain(want) } {
        let _ = ready.send(Err(e));
        return Stats::default();
    }
    if live {
        let mut s = shared.slots.lock().unwrap();
        s.ptr = ptrs;
    }
    shared.cur_w.store(gfx.extent.width, SeqCst);
    shared.cur_h.store(gfx.extent.height, SeqCst);
    let info = format!("{}; xdg configured after {:?}; WAYLAND_DISPLAY={:?} XDG_RUNTIME_DIR={:?}; swapchain {}x{} x{} images",
        gfx.info, configured_after, std::env::var("WAYLAND_DISPLAY").ok(), std::env::var("XDG_RUNTIME_DIR").ok(), gfx.extent.width, gfx.extent.height, gfx.images.len());
    let _ = ready.send(Ok(info.clone()));

    let mut times = Vec::new();
    let mut last = Instant::now();
    let mut frame_no = 0u32;
    let mut window_alive = true;
    let mut need_recreate = false;
    loop {
        if shared.stop.load(SeqCst) {
            break;
        }
        if let Mode::Smoke { frames } = mode {
            if frame_no >= frames {
                break;
            }
        }
        pump(&mut queue, &mut app);
        if app.closed && window_alive {
            window_alive = false;
            shared.closed.store(true, SeqCst);
            log!("compositor asked the window to close; releasing it, the thread stays");
            unsafe {
                let _ = gfx.dev.device_wait_idle();
                if gfx.swapchain != vk::SwapchainKHR::null() {
                    gfx.sc_ext.destroy_swapchain(gfx.swapchain, None);
                    gfx.swapchain = vk::SwapchainKHR::null();
                }
                gfx.surf_ext.destroy_surface(gfx.surface, None);
                gfx.surface = vk::SurfaceKHR::null();
                gfx.images.clear();
            }
            top.destroy();
            surface.destroy();
            let _ = queue.flush();
        }
        if !window_alive {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        let new_want = (if app.want_w > 0 { app.want_w } else { want.0 }, if app.want_h > 0 { app.want_h } else { want.1 });
        if new_want != want || need_recreate {
            want = new_want;
            need_recreate = false;
            if let Err(e) = unsafe { gfx.make_swapchain(want) } {
                log!("resize failed: {e}");
                shared.closed.store(true, SeqCst);
                window_alive = false;
                continue;
            }
            if (gfx.extent.width, gfx.extent.height) != (shared.cur_w.load(SeqCst), shared.cur_h.load(SeqCst)) {
                shared.resizes.fetch_add(1, SeqCst);
            }
            shared.cur_w.store(gfx.extent.width, SeqCst);
            shared.cur_h.store(gfx.extent.height, SeqCst);
        }
        // Take the newest staged frame, if any.
        let mut upload: Option<usize> = None;
        if live {
            let mut s = shared.slots.lock().unwrap();
            if let Some(i) = s.latest.take() {
                if s.state[i] == SlotState::Ready {
                    s.state[i] = SlotState::Uploading;
                    upload = Some(i);
                }
            }
        }
        let (sw, sh) = (shared.src_w, shared.src_h);
        let fno = frame_no;
        let src_ready = gfx.src_ready;
        let mut draw = |g: &Gfx, img: vk::Image, ext: vk::Extent2D| unsafe {
            if !live {
                let v = (fno as f32 / 120.0).fract();
                g.dev.cmd_clear_color_image(g.cmd, img, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [v, 0.4, 1.0 - v, 1.0] }, &[Gfx::range()]);
                return;
            }
            let t = (vk::PipelineStageFlags::TRANSFER, vk::AccessFlags::TRANSFER_WRITE);
            let r = (vk::PipelineStageFlags::TRANSFER, vk::AccessFlags::TRANSFER_READ);
            if let Some(i) = upload {
                let (old, srcst) = if src_ready { (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, r) } else { (vk::ImageLayout::UNDEFINED, (vk::PipelineStageFlags::TOP_OF_PIPE, vk::AccessFlags::empty())) };
                g.barrier(g.src_image, old, vk::ImageLayout::TRANSFER_DST_OPTIMAL, srcst, t);
                let l = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
                g.dev.cmd_copy_buffer_to_image(g.cmd, g.bufs[i], g.src_image, vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::BufferImageCopy::default().image_subresource(l).image_extent(vk::Extent3D { width: sw, height: sh, depth: 1 })]);
                g.barrier(g.src_image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, t, r);
                g.blit_letterboxed(img, ext, sw, sh);
            } else if src_ready {
                g.blit_letterboxed(img, ext, sw, sh);
            } else {
                g.dev.cmd_clear_color_image(g.cmd, img, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [0.1, 0.1, 0.1, 1.0] }, &[Gfx::range()]);
            }
        };
        match unsafe { gfx.frame(&mut draw) } {
            Ok(re) => {
                need_recreate |= re;
            }
            Err(e) => {
                log!("frame error: {e}");
                shared.closed.store(true, SeqCst);
                window_alive = false;
            }
        }
        if let Some(i) = upload {
            gfx.src_ready = true;
            shared.uploads.fetch_add(1, SeqCst);
            shared.slots.lock().unwrap().state[i] = SlotState::Free;
        }
        shared.presented.fetch_add(1, SeqCst);
        frame_no += 1;
        let now = Instant::now();
        times.push(now.duration_since(last).as_secs_f64() * 1e3);
        last = now;
    }
    if !times.is_empty() {
        times.remove(0);
    }
    let (mean, max, min) = summarize(&times);
    unsafe {
        if window_alive {
            gfx.teardown();
        } else {
            // swapchain and surface were already released
            gfx.swapchain = vk::SwapchainKHR::null();
            gfx.surface = vk::SurfaceKHR::null();
            let _ = gfx.dev.device_wait_idle();
            for s in gfx.render_sems.drain(..) {
                gfx.dev.destroy_semaphore(s, None);
            }
            gfx.dev.destroy_semaphore(gfx.acquire_sem, None);
            gfx.dev.destroy_fence(gfx.fence, None);
            gfx.dev.destroy_command_pool(gfx.pool, None);
            for i in 0..2 {
                if gfx.bufs[i] != vk::Buffer::null() {
                    gfx.dev.destroy_buffer(gfx.bufs[i], None);
                    gfx.dev.free_memory(gfx.bufs_mem[i], None);
                }
            }
            if gfx.src_image != vk::Image::null() {
                gfx.dev.destroy_image(gfx.src_image, None);
                gfx.dev.free_memory(gfx.src_mem, None);
            }
            gfx.dev.destroy_device(None);
            gfx.inst.destroy_instance(None);
        }
    }
    drop(top);
    drop(conn);
    Stats { frames: frame_no as u64, mean_ms: mean, max_ms: max, min_ms: min, info }
}

fn spawn(mode: Mode, title: String, w: u32, h: u32, src: (u32, u32)) -> Result<Window, String> {
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false), closed: AtomicBool::new(false), cur_w: AtomicU32::new(0), cur_h: AtomicU32::new(0),
        presented: AtomicU64::new(0), uploads: AtomicU64::new(0), dropped: AtomicU64::new(0), resizes: AtomicU32::new(0),
        src_w: src.0, src_h: src.1,
        slots: Mutex::new(Slots { state: [SlotState::Free; 2], ptr: [SendPtr(std::ptr::null_mut()), SendPtr(std::ptr::null_mut())], latest: None }),
    });
    let (tx, rx) = mpsc::channel();
    let sh = shared.clone();
    let thread = std::thread::Builder::new().name("tessera-window".into()).spawn(move || {
        let tx2 = tx.clone();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| window_thread(mode, title, w, h, sh, tx))) {
            Ok(s) => s,
            Err(_) => {
                let _ = tx2.send(Err("window thread panicked".into()));
                Stats::default()
            }
        }
    }).map_err(|e| e.to_string())?;
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(info)) => {
            log!("window up: {info}");
            Ok(Window { shared, thread: Some(thread) })
        }
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            shared.stop.store(true, SeqCst);
            Err("window thread did not report within 10 s".into())
        }
    }
}

// ---------------------------------------------------------------- entries

static WINDOWS: Mutex<Option<HashMap<u64, Window>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Status codes returned in `status` (the NTSTATUS return of every entry is 0 unless the entry panicked).
const OK: u32 = 0;
const ERR_CREATE: u32 = 1;
const ERR_NO_WINDOW: u32 = 2;
const ERR_SIZE: u32 = 3;
const ERR_CLOSED: u32 = 4;

fn cstr(p: u64) -> String {
    if p == 0 {
        return "tessera".into();
    }
    unsafe { CStr::from_ptr(p as *const std::ffi::c_char).to_string_lossy().into_owned() }
}
fn write_msg(buf: u64, cap: u32, msg: &str) {
    if buf == 0 || cap == 0 {
        return;
    }
    let n = msg.len().min(cap as usize - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(msg.as_ptr(), buf as *mut u8, n);
        *(buf as *mut u8).add(n) = 0;
    }
}

#[repr(C)]
struct SmokeArgs {
    frames: u32,
    status: u32,
    width: u32,
    height: u32,
    title: u64,
    msg_buf: u64,
    msg_cap: u32,
    pad: u32,
    out_frames: u64,
    out_mean_ms: f64,
    out_max_ms: f64,
    out_min_ms: f64,
    out_total_ms: f64,
}
extern "C" fn smoke(p: *mut c_void) -> u32 {
    guard(|| {
        let a = unsafe { &mut *(p as *mut SmokeArgs) };
        let t = Instant::now();
        // The window lives on a thread of its own; this call waits for it.
        let res = spawn(Mode::Smoke { frames: a.frames }, cstr(a.title), a.width, a.height, (1, 1));
        match res {
            Ok(mut w) => {
                let st = w.thread.take().unwrap().join().unwrap_or_default();
                a.status = OK;
                a.out_frames = st.frames;
                a.out_mean_ms = st.mean_ms;
                a.out_max_ms = st.max_ms;
                a.out_min_ms = st.min_ms;
                write_msg(a.msg_buf, a.msg_cap, &st.info);
            }
            Err(e) => {
                a.status = ERR_CREATE;
                write_msg(a.msg_buf, a.msg_cap, &e);
            }
        }
        a.out_total_ms = t.elapsed().as_secs_f64() * 1e3;
    })
}

#[repr(C)]
struct CreateArgs {
    width: u32,
    height: u32,
    src_w: u32,
    src_h: u32,
    title: u64,
    msg_buf: u64,
    msg_cap: u32,
    status: u32,
    out_handle: u64,
}
extern "C" fn create(p: *mut c_void) -> u32 {
    guard(|| {
        let a = unsafe { &mut *(p as *mut CreateArgs) };
        match spawn(Mode::Live, cstr(a.title), a.width, a.height, (a.src_w, a.src_h)) {
            Ok(w) => {
                let h = NEXT.fetch_add(1, SeqCst);
                WINDOWS.lock().unwrap().get_or_insert_with(HashMap::new).insert(h, w);
                a.out_handle = h;
                a.status = OK;
            }
            Err(e) => {
                a.status = ERR_CREATE;
                write_msg(a.msg_buf, a.msg_cap, &e);
            }
        }
    })
}

#[repr(C)]
struct PresentArgs {
    handle: u64,
    rgba: u64,
    width: u32,
    height: u32,
    stride: u32, // bytes per row; 0 = width * 4
    status: u32,
}
extern "C" fn present(p: *mut c_void) -> u32 {
    guard(|| {
        let a = unsafe { &mut *(p as *mut PresentArgs) };
        let shared = match WINDOWS.lock().unwrap().as_ref().and_then(|m| m.get(&a.handle)) {
            Some(w) => w.shared.clone(),
            None => {
                a.status = ERR_NO_WINDOW;
                return;
            }
        };
        if shared.closed.load(SeqCst) {
            a.status = ERR_CLOSED;
            return;
        }
        if a.width != shared.src_w || a.height != shared.src_h {
            a.status = ERR_SIZE;
            return;
        }
        let row = (a.width * 4) as usize;
        let stride = if a.stride == 0 { row } else { a.stride as usize };
        let idx = {
            let mut s = shared.slots.lock().unwrap();
            let i = match (0..2).find(|&i| s.state[i] == SlotState::Free) {
                Some(i) => i,
                None => match (0..2).find(|&i| s.state[i] == SlotState::Ready) {
                    Some(i) => {
                        shared.dropped.fetch_add(1, SeqCst); // the window thread never showed the older frame
                        i
                    }
                    None => {
                        a.status = ERR_CLOSED;
                        return;
                    }
                },
            };
            s.state[i] = SlotState::Filling;
            if s.latest == Some(i) {
                s.latest = None;
            }
            i
        };
        let dst = shared.slots.lock().unwrap().ptr[idx].0;
        for y in 0..a.height as usize {
            unsafe { std::ptr::copy_nonoverlapping((a.rgba as *const u8).add(y * stride), dst.add(y * row), row) };
        }
        let mut s = shared.slots.lock().unwrap();
        s.state[idx] = SlotState::Ready;
        s.latest = Some(idx);
        a.status = OK;
    })
}

#[repr(C)]
struct StateArgs {
    handle: u64,
    status: u32,
    closed: u32,
    cur_w: u32,
    cur_h: u32,
    presented: u64,
    uploads: u64,
    dropped: u64,
    resizes: u32,
    pad: u32,
}
extern "C" fn state(p: *mut c_void) -> u32 {
    guard(|| {
        let a = unsafe { &mut *(p as *mut StateArgs) };
        match WINDOWS.lock().unwrap().as_ref().and_then(|m| m.get(&a.handle)) {
            Some(w) => {
                let s = &w.shared;
                a.closed = s.closed.load(SeqCst) as u32;
                a.cur_w = s.cur_w.load(SeqCst);
                a.cur_h = s.cur_h.load(SeqCst);
                a.presented = s.presented.load(SeqCst);
                a.uploads = s.uploads.load(SeqCst);
                a.dropped = s.dropped.load(SeqCst);
                a.resizes = s.resizes.load(SeqCst);
                a.status = OK;
            }
            None => a.status = ERR_NO_WINDOW,
        }
    })
}

#[repr(C)]
struct DestroyArgs {
    handle: u64,
    status: u32,
    pad: u32,
    out_frames: u64,
    out_mean_ms: f64,
    out_max_ms: f64,
    out_min_ms: f64,
}
extern "C" fn destroy(p: *mut c_void) -> u32 {
    guard(|| {
        let a = unsafe { &mut *(p as *mut DestroyArgs) };
        let w = WINDOWS.lock().unwrap().as_mut().and_then(|m| m.remove(&a.handle));
        match w {
            Some(mut w) => {
                w.shared.stop.store(true, SeqCst);
                let st = w.thread.take().unwrap().join().unwrap_or_default();
                a.out_frames = st.frames;
                a.out_mean_ms = st.mean_ms;
                a.out_max_ms = st.max_ms;
                a.out_min_ms = st.min_ms;
                a.status = OK;
            }
            None => a.status = ERR_NO_WINDOW,
        }
    })
}

// ---- option (b), measured here: present onto an X11 window that Wine owns (its id comes from the PE side)

#[link(name = "X11")]
extern "C" {
    fn XOpenDisplay(name: *const std::ffi::c_char) -> *mut c_void;
    fn XCloseDisplay(d: *mut c_void) -> i32;
}

#[repr(C)]
struct XwinArgs {
    x_window: u64,
    frames: u32,
    status: u32,
    msg_buf: u64,
    msg_cap: u32,
    pad: u32,
    out_frames: u64,
    out_mean_ms: f64,
    out_max_ms: f64,
    out_w: u32,
    out_h: u32,
    out_resizes: u32,
    pad2: u32,
}
fn xwin_run(a: &mut XwinArgs) -> Result<String, String> {
    unsafe {
        let dpy = XOpenDisplay(std::ptr::null());
        if dpy.is_null() {
            return Err(format!("XOpenDisplay failed (DISPLAY={:?})", std::env::var("DISPLAY")));
        }
        let (mut g, _) = Gfx::new(Target::X(dpy, a.x_window), None)?;
        g.make_swapchain((0, 0))?;
        let mut times = Vec::new();
        let mut last = Instant::now();
        let (mut resizes, mut n) = (0u32, 0u32);
        let mut need = false;
        while n < a.frames {
            if need {
                g.make_swapchain((0, 0))?;
                resizes += 1;
                need = false;
            }
            let fno = n;
            let mut draw = |g: &Gfx, img: vk::Image, _e: vk::Extent2D| {
                let v = (fno as f32 / 120.0).fract();
                g.dev.cmd_clear_color_image(g.cmd, img, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [v, 0.4, 1.0 - v, 1.0] }, &[Gfx::range()]);
            };
            need = g.frame(&mut draw)?;
            n += 1;
            let now = Instant::now();
            times.push(now.duration_since(last).as_secs_f64() * 1e3);
            last = now;
        }
        times.remove(0);
        let (mean, max, _) = summarize(&times);
        a.out_frames = n as u64;
        a.out_mean_ms = mean;
        a.out_max_ms = max;
        a.out_w = g.extent.width;
        a.out_h = g.extent.height;
        a.out_resizes = resizes;
        let info = g.info.clone();
        g.teardown();
        XCloseDisplay(dpy);
        Ok(info)
    }
}
extern "C" fn xwin(p: *mut c_void) -> u32 {
    guard(|| {
        let a = unsafe { &mut *(p as *mut XwinArgs) };
        // On a thread of its own, as every other window here; the caller waits.
        let ap = a as *mut XwinArgs as usize;
        let r = std::thread::spawn(move || {
            let a = unsafe { &mut *(ap as *mut XwinArgs) };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| xwin_run(a))).unwrap_or_else(|_| Err("panic".into()))
        })
        .join()
        .unwrap_or_else(|_| Err("join".into()));
        match r {
            Ok(info) => {
                a.status = OK;
                write_msg(a.msg_buf, a.msg_cap, &info);
            }
            Err(e) => {
                a.status = ERR_CREATE;
                write_msg(a.msg_buf, a.msg_cap, &e);
            }
        }
    })
}

extern "C" fn noop(_: *mut c_void) -> u32 {
    0
}

/// A panic must not unwind into Wine's dispatcher.
fn guard(f: impl FnOnce()) -> u32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(()) => 0,
        Err(_) => 0xC0000001,
    }
}

#[no_mangle]
#[used]
pub static __wine_unix_call_funcs: [extern "C" fn(*mut c_void) -> u32; 6] = [smoke, create, present, state, destroy, xwin];
