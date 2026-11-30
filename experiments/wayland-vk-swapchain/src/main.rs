//! Option (ii): a native window on Wayland (raw wayland-client, no toolkit) + VK_KHR_wayland_surface + swapchain.
//! Opens a 640x360 window for about 120 frames, clears each swapchain image to a changing colour, presents,
//! prints timing, exits. No Wine involved.
use ash::{khr, vk, Entry};
use std::ffi::{c_void, CStr};
use std::time::Instant;
use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[derive(Default)]
struct App {
    compositor: Option<wl_compositor::WlCompositor>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    configured: bool,
    closed: bool,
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
        if let xdg_wm_base::Event::Ping { serial } = e { w.pong(serial); }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for App {
    fn event(s: &mut Self, x: &xdg_surface::XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = e { x.ack_configure(serial); s.configured = true; }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for App {
    fn event(s: &mut Self, _: &xdg_toplevel::XdgToplevel, e: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Close = e { s.closed = true; }
    }
}
delegate_noop!(App: wl_compositor::WlCompositor);
delegate_noop!(App: wl_surface::WlSurface);

fn main() {
    let t_total = Instant::now();
    let conn = Connection::connect_to_env().expect("connect to the Wayland compositor");
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut app = App::default();
    conn.display().get_registry(&qh, ());
    queue.roundtrip(&mut app).unwrap();
    let (comp, wm) = (app.compositor.clone().expect("wl_compositor"), app.wm.clone().expect("xdg_wm_base"));
    let surface = comp.create_surface(&qh, ());
    let xs = wm.get_xdg_surface(&surface, &qh, ());
    let top = xs.get_toplevel(&qh, ());
    top.set_title("tessera wayland-vk-swapchain test".into());
    top.set_app_id("tessera-test".into());
    surface.commit();
    while !app.configured { queue.blocking_dispatch(&mut app).unwrap(); }
    println!("wayland: connected, xdg toplevel configured after {:?}", t_total.elapsed());

    unsafe {
        let display_ptr = conn.backend().display_ptr() as *mut c_void;
        let surface_ptr = surface.id().as_ptr() as *mut c_void;
        let entry = Entry::load().unwrap();
        let exts = [khr::surface::NAME.as_ptr(), khr::wayland_surface::NAME.as_ptr()];
        let app_info = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let inst = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app_info).enabled_extension_names(&exts), None).unwrap();
        let phys = inst.enumerate_physical_devices().unwrap()[0];
        println!("device: {}", CStr::from_ptr(inst.get_physical_device_properties(phys).device_name.as_ptr()).to_string_lossy());
        let wl_ext = khr::wayland_surface::Instance::new(&entry, &inst);
        let vk_surface = wl_ext.create_wayland_surface(&vk::WaylandSurfaceCreateInfoKHR::default()
            .display(display_ptr).surface(surface_ptr), None).expect("vkCreateWaylandSurfaceKHR");
        let surf_ext = khr::surface::Instance::new(&entry, &inst);
        let present_ok = surf_ext.get_physical_device_surface_support(phys, 0, vk_surface).unwrap();
        println!("queue family 0 can present to the Wayland surface: {present_ok}");
        let modes = surf_ext.get_physical_device_surface_present_modes(phys, vk_surface).unwrap();
        let caps = surf_ext.get_physical_device_surface_capabilities(phys, vk_surface).unwrap();
        let fmts = surf_ext.get_physical_device_surface_formats(phys, vk_surface).unwrap();
        println!("present modes {modes:?}; min/max images {}/{}; current extent {}x{}; first format {:?}",
            caps.min_image_count, caps.max_image_count, caps.current_extent.width, caps.current_extent.height, fmts[0].format);
        let prio = [1.0f32];
        let q = [vk::DeviceQueueCreateInfo::default().queue_family_index(0).queue_priorities(&prio)];
        let dexts = [khr::swapchain::NAME.as_ptr()];
        let dev = inst.create_device(phys, &vk::DeviceCreateInfo::default().queue_create_infos(&q).enabled_extension_names(&dexts), None).unwrap();
        let queue_vk = dev.get_device_queue(0, 0);
        let sc_ext = khr::swapchain::Device::new(&inst, &dev);
        let extent = if caps.current_extent.width == u32::MAX { vk::Extent2D { width: 640, height: 360 } } else { caps.current_extent };
        let mode = if modes.contains(&vk::PresentModeKHR::MAILBOX) { vk::PresentModeKHR::MAILBOX } else { vk::PresentModeKHR::FIFO };
        let sc = sc_ext.create_swapchain(&vk::SwapchainCreateInfoKHR::default().surface(vk_surface)
            .min_image_count(caps.min_image_count.max(3)).image_format(fmts[0].format).image_color_space(fmts[0].color_space)
            .image_extent(extent).image_array_layers(1).image_usage(vk::ImageUsageFlags::TRANSFER_DST)
            .pre_transform(caps.current_transform).composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE).present_mode(mode).clipped(true), None)
            .expect("vkCreateSwapchainKHR");
        let images = sc_ext.get_swapchain_images(sc).unwrap();
        println!("swapchain created: {}x{}, {} images, present mode {:?}", extent.width, extent.height, images.len(), mode);
        let pool = dev.create_command_pool(&vk::CommandPoolCreateInfo::default().flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None).unwrap();
        let cmd = dev.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).unwrap()[0];
        let acquire_sem = dev.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap();
        let render_sems: Vec<_> = images.iter().map(|_| dev.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap()).collect();
        let fence = dev.create_fence(&vk::FenceCreateInfo::default(), None).unwrap();
        let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
        let mut times = Vec::new();
        let mut last = Instant::now();
        for frame in 0..120u32 {
            queue.dispatch_pending(&mut app).unwrap();
            let (idx, _) = sc_ext.acquire_next_image(sc, u64::MAX, acquire_sem, vk::Fence::null()).unwrap();
            let img = images[idx as usize];
            dev.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default()).unwrap();
            let bar = |old, new, src, dst| vk::ImageMemoryBarrier::default().old_layout(old).new_layout(new)
                .src_access_mask(src).dst_access_mask(dst).image(img).subresource_range(range)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED).dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
            dev.cmd_pipeline_barrier(cmd, vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[],
                &[bar(vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE)]);
            let v = (frame as f32 / 120.0).fract();
            dev.cmd_clear_color_image(cmd, img, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [v, 0.4, 1.0 - v, 1.0] }, &[range]);
            dev.cmd_pipeline_barrier(cmd, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::BOTTOM_OF_PIPE, vk::DependencyFlags::empty(), &[], &[],
                &[bar(vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::PRESENT_SRC_KHR, vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::empty())]);
            dev.end_command_buffer(cmd).unwrap();
            let waits = [acquire_sem]; let stages = [vk::PipelineStageFlags::TRANSFER];
            let sigs = [render_sems[idx as usize]]; let cmds = [cmd];
            dev.queue_submit(queue_vk, &[vk::SubmitInfo::default().wait_semaphores(&waits).wait_dst_stage_mask(&stages).command_buffers(&cmds).signal_semaphores(&sigs)], fence).unwrap();
            let chains = [sc]; let idxs = [idx];
            sc_ext.queue_present(queue_vk, &vk::PresentInfoKHR::default().wait_semaphores(&sigs).swapchains(&chains).image_indices(&idxs)).unwrap();
            dev.wait_for_fences(&[fence], true, u64::MAX).unwrap();
            dev.reset_fences(&[fence]).unwrap();
            let now = Instant::now();
            times.push(now.duration_since(last).as_secs_f64() * 1e3);
            last = now;
        }
        times.remove(0);
        let mean = times.iter().sum::<f64>() / times.len() as f64;
        println!("presented 120 frames: mean frame interval {:.2} ms, max {:.2} ms (mode {:?}); total run {:?}",
            mean, times.iter().cloned().fold(0.0, f64::max), mode, t_total.elapsed());
        dev.device_wait_idle().unwrap();
        sc_ext.destroy_swapchain(sc, None);
        surf_ext.destroy_surface(vk_surface, None);
    }
    println!("closed by compositor during the run: {}", app.closed);
}
