//! The window (`docs/research/22-wine-window.md`, options (a) and (b2); `docs/research/25-first-live-picture.md`;
//! `docs/research/27-one-window.md`).
//!
//! A [`Presenter`] shows the pictures the live engine presents either in a native Wayland toplevel titled "tessera"
//! ([`PresentTarget::OwnWaylandWindow`]) or on the X11 drawable of the title's own Wine window
//! ([`PresentTarget::WineX11Drawable`], a `VK_KHR_xcb_surface` on our own xcb connection). It uses the
//! engine's own Vulkan instance and device (made with [`crate::device::GpuOptions::surface`]), so a picture never leaves
//! the card: the engine thread copies the presented image into one of two images the presenter owns
//! ([`Presenter::present_image`], one `vkCmdCopyImage` on the engine's queue, waited for), and the window thread blits the
//! newest of them, letterboxed, into a swapchain image at the display's pace and presents it. The engine therefore never
//! waits for the display: when both images are busy the frame is dropped and counted.
//!
//! Everything that touches Wayland or the swapchain runs on the window thread. Both threads submit on the device's one
//! queue under [`tessera_pool::Gpu::lock_queue`]. The window API is the one proposed in `docs/research/22` (section 4).
//!
//! The X target uses xcb through `dlopen("libxcb.so.1")`, not Xlib: Xlib has one process-wide error handler (the one
//! Wine's winex11 installs in this same process), and an error on our connection (the window destroyed under us) would reach
//! it; xcb has no handler, an error comes back as a reply or an event on our own connection and is read by our code only.
//! The window's liveness is polled with `GetGeometry` on that connection every 100 ms.
//!
//! // shortcut: the swapchain is made in a `B8G8R8A8_UNORM` (or `R8G8B8A8_UNORM`) format, vsync (`FIFO`), with no colour
//! management and no HDR; the blit filter is linear. A source that is not a colour format a blit accepts is refused.

use std::sync::Arc;
use tessera_pool::Gpu;

/// Where the pictures go.
#[derive(Clone, Debug)]
pub enum PresentTarget {
    /// Option (a): an xdg toplevel of our own on the host's Wayland display (`WAYLAND_DISPLAY` of the unix side).
    OwnWaylandWindow {
        /// The window title.
        title: String,
        /// The size the window asks for before the compositor says otherwise.
        initial_size: (u32, u32),
    },
    /// Option (b2): the X11 drawable of the title's window (from `ExtEscape` on the Windows side).
    WineX11Drawable {
        /// The X window id.
        drawable: u64,
    },
}

/// How a [`Presenter`] is made.
#[derive(Clone, Debug)]
pub struct PresenterConfig {
    /// Where the pictures go.
    pub target: PresentTarget,
    /// Wait for the display's refresh (`FIFO`); false takes `MAILBOX` or `IMMEDIATE` when the surface has one.
    pub vsync: bool,
}

impl PresenterConfig {
    /// The window of the first live picture: titled "tessera", 1280 by 720 until the compositor says otherwise, vsync on
    /// unless `TESSERA_WINDOW_VSYNC=0`.
    pub fn first_picture() -> PresenterConfig {
        PresenterConfig {
            target: PresentTarget::OwnWaylandWindow { title: "tessera".into(), initial_size: (1280, 720) },
            vsync: std::env::var("TESSERA_WINDOW_VSYNC").map_or(true, |v| v.trim() != "0"),
        }
    }
}

/// What [`Presenter::present_image`] did with a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentResult {
    /// Copied; the window thread shows it next.
    Shown,
    /// Not shown: both images were busy (counted in [`WindowState::dropped`]).
    Dropped,
    /// The window was closed (by the compositor) or the window thread ended; nothing is shown any more.
    Closed,
    /// The image cannot be shown (a depth format, or a format a blit does not take).
    Unsupported,
}

/// What the window has done so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowState {
    /// The window is gone.
    pub closed: bool,
    /// Size of the swapchain now.
    pub size: (u32, u32),
    /// Pictures put on the display.
    pub presented: u64,
    /// Pictures copied into an image of ours.
    pub copies: u64,
    /// Pictures dropped (no free image) or replaced before they were shown.
    pub dropped: u64,
    /// Swapchain re-creations.
    pub resizes: u32,
}

/// The letterbox of a `src` picture in a `dst` window: `(x, y, width, height)` of the picture's rectangle, centred, the
/// largest that keeps the aspect ratio. Zero sizes give a 1 by 1 rectangle at the origin.
pub fn letterbox(src: (u32, u32), dst: (u32, u32)) -> (i32, i32, i32, i32) {
    if src.0 == 0 || src.1 == 0 || dst.0 == 0 || dst.1 == 0 {
        return (0, 0, 1, 1);
    }
    let scale = (f64::from(dst.0) / f64::from(src.0)).min(f64::from(dst.1) / f64::from(src.1));
    let w = ((f64::from(src.0) * scale).round() as i32).clamp(1, dst.0 as i32);
    let h = ((f64::from(src.1) * scale).round() as i32).clamp(1, dst.1 as i32);
    ((dst.0 as i32 - w) / 2, (dst.1 as i32 - h) / 2, w, h)
}

/// Whether `TESSERA_LIVE_PRESENT_TRACE` asks for the per-present line (`1` turns it on; unset or anything else is off).
pub fn present_trace_from(v: Option<&str>) -> bool {
    v.is_some_and(|v| v.trim() == "1")
}

/// The brightness grid: 16 by 9 points.
pub const LUMA_GRID: (u32, u32) = (16, 9);

/// Bytes the brightness probe reserves per grid point (the widest texel it decodes is 8 bytes).
const LUMA_TEXEL_SLOT: usize = 8;

/// The pixel of each grid point in a picture of `size`: the centre of each of 16 by 9 equal cells, row by row. Empty when
/// the picture is smaller than the grid.
pub fn luma_points(size: (u32, u32)) -> Vec<(u32, u32)> {
    if size.0 < LUMA_GRID.0 || size.1 < LUMA_GRID.1 {
        return Vec::new();
    }
    let mut v = Vec::with_capacity((LUMA_GRID.0 * LUMA_GRID.1) as usize);
    for gy in 0..LUMA_GRID.1 {
        for gx in 0..LUMA_GRID.0 {
            let x = (u64::from(size.0) * (2 * u64::from(gx) + 1) / (2 * u64::from(LUMA_GRID.0))) as u32;
            let y = (u64::from(size.1) * (2 * u64::from(gy) + 1) / (2 * u64::from(LUMA_GRID.1))) as u32;
            v.push((x, y));
        }
    }
    v
}

/// Bytes of one texel of the formats the brightness probe decodes; `None` for any other format.
pub fn luma_texel_bytes(format: ash::vk::Format) -> Option<usize> {
    use ash::vk::Format as F;
    match format {
        F::R8G8B8A8_UNORM | F::R8G8B8A8_SRGB | F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB | F::A2B10G10R10_UNORM_PACK32 => Some(4),
        F::R16G16B16A16_SFLOAT => Some(8),
        _ => None,
    }
}

fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = i32::from((h >> 10) & 0x1f);
    let m = f32::from(h & 0x3ff);
    match e {
        0 => sign * m * 2f32.powi(-24),
        31 => sign * if m == 0.0 { f32::INFINITY } else { f32::NAN },
        _ => sign * (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

/// Rec. 709 weights of the stored channel values of one texel (no transfer function applied, no clamp, so a float
/// picture above 1.0 reads above 1.0). `None` for a format not in [`luma_texel_bytes`] or too few bytes.
pub fn texel_luma(format: ash::vk::Format, b: &[u8]) -> Option<f32> {
    use ash::vk::Format as F;
    let w = |r: f32, g: f32, bl: f32| 0.2126 * r + 0.7152 * g + 0.0722 * bl;
    let n = luma_texel_bytes(format)?;
    let b = b.get(..n)?;
    Some(match format {
        F::R8G8B8A8_UNORM | F::R8G8B8A8_SRGB => w(f32::from(b[0]), f32::from(b[1]), f32::from(b[2])) / 255.0,
        F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB => w(f32::from(b[2]), f32::from(b[1]), f32::from(b[0])) / 255.0,
        F::A2B10G10R10_UNORM_PACK32 => {
            let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            w((v & 0x3ff) as f32, ((v >> 10) & 0x3ff) as f32, ((v >> 20) & 0x3ff) as f32) / 1023.0
        }
        _ => {
            let h = |i: usize| half_to_f32(u16::from_le_bytes([b[2 * i], b[2 * i + 1]]));
            w(h(0), h(1), h(2))
        }
    })
}

/// The mean of [`texel_luma`] over the grid texels packed `LUMA_TEXEL_SLOT` bytes apart in `raw`; `None` when nothing
/// decodes.
pub fn mean_luma(format: ash::vk::Format, raw: &[u8]) -> Option<f32> {
    let vals: Vec<f32> = raw.chunks(LUMA_TEXEL_SLOT).filter_map(|c| texel_luma(format, c)).filter(|v| v.is_finite()).collect();
    (!vals.is_empty()).then(|| vals.iter().sum::<f32>() / vals.len() as f32)
}

/// A word for what the window copy did, for the trace line.
pub fn result_kind(r: &Result<PresentResult, String>) -> &'static str {
    match r {
        Ok(PresentResult::Shown) => "shown",
        Ok(PresentResult::Dropped) => "dropped",
        Ok(PresentResult::Closed) => "closed",
        Ok(PresentResult::Unsupported) => "unsupported",
        Err(_) => "error",
    }
}

/// What one trace line says.
#[derive(Clone, Debug, PartialEq)]
pub struct PresentTraceLine {
    /// The present number.
    pub n: u64,
    /// The resource of each plane.
    pub planes: Vec<u32>,
    /// The Vulkan image handle given to the window copy (0 when none).
    pub img: u64,
    /// Its size.
    pub size: (u32, u32),
    /// Its Vulkan format as a raw number.
    pub fmt: i32,
    /// `shown`, `dropped`, `closed`, `unsupported`, `error`, or `skipped` / `noscene` when no copy was made.
    pub result: &'static str,
    /// The mean brightness of the grid, when measured.
    pub luma: Option<f32>,
    /// The window's counters after the copy: pictures put on the display, copies made, pictures dropped.
    pub window: (u64, u64, u64),
    /// `plane` (the plane's own image) or `composite` (an image the composer made).
    pub path: &'static str,
    /// The first 16 bytes of the most recent small read-back as four `f32` (`TESSERA_LIVE_READBACK=1`).
    pub rb: Option<[f32; 4]>,
}

impl PresentTraceLine {
    /// The line, without a newline.
    pub fn format(&self) -> String {
        let src: Vec<String> = self.planes.iter().map(|p| format!("{p:#x}")).collect();
        let luma = self.luma.map_or_else(|| "n/a".to_string(), |l| format!("{l:.4}"));
        let rb = self.rb.map_or_else(String::new, |v| format!(" rb={}", crate::readback::format_rb(v)));
        format!(
            "tessera-present: n={} planes={} src={} img={:#x} size={}x{} fmt={} result={} luma={} shown={} copies={} dropped={} path={}{rb}",
            self.n,
            self.planes.len(),
            src.join(","),
            self.img,
            self.size.0,
            self.size.1,
            self.fmt,
            self.result,
            luma,
            self.window.0,
            self.window.1,
            self.window.2,
            self.path
        )
    }
}

#[cfg(any(feature = "window", test))]
#[path = "hud.rs"]
pub(crate) mod hud;

#[cfg(feature = "window")]
mod imp {
    use super::*;
    use crate::compose::HudOverlay;
    use crate::periodic::{self, M};
    use crate::stats::Stats;
    use crate::submit::{Engine, FrameAcc};
    use ash::{Entry, khr, vk};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
    use std::sync::{Condvar, Mutex, mpsc};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use tessera_proto::{Opcode, queue::PlaneParams};
    use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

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
                xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 => {
                    s.want_w = width as u32;
                    s.want_h = height as u32;
                }
                _ => {}
            }
        }
    }
    delegate_noop!(App: wl_compositor::WlCompositor);
    delegate_noop!(App: wl_surface::WlSurface);

    /// Reads what the compositor sent (libwayland reads without blocking) and dispatches it. `dispatch_pending` alone never
    /// receives a configure or a close event (`docs/research/22`, rule 2).
    fn pump(queue: &mut EventQueue<App>, app: &mut App) {
        let _ = queue.flush();
        if let Some(g) = queue.prepare_read() {
            let _ = g.read();
        }
        let _ = queue.dispatch_pending(app);
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum SlotState {
        Free,
        Filling,
        Ready,
        Showing,
    }

    /// What a slot image is filled from.
    #[derive(Clone, Copy)]
    enum Source {
        Image(vk::Image),
        Clear([f32; 4]),
    }

    struct SlotImage {
        image: vk::Image,
        memory: vk::DeviceMemory,
        size: (u32, u32),
        format: vk::Format,
        /// The image was copied into at least once (so it is in `TRANSFER_SRC_OPTIMAL`).
        used: bool,
    }

    struct Slots {
        state: [SlotState; 2],
        image: [Option<SlotImage>; 2],
        /// The slot the window thread shows next.
        latest: Option<usize>,
    }

    struct Shared {
        gpu: Arc<Gpu>,
        stop: AtomicBool,
        closed: AtomicBool,
        cur_w: AtomicU32,
        cur_h: AtomicU32,
        presented: AtomicU64,
        copies: AtomicU64,
        dropped: AtomicU64,
        resizes: AtomicU32,
        slots: Mutex<Slots>,
        wake: Condvar,
        hud_bitmap: Option<Mutex<Option<Arc<hud::Bitmap>>>>,
    }

    /// The command buffer and fence of the engine-side copy (used from the engine thread only).
    struct CopyState {
        pool: vk::CommandPool,
        cmd: vk::CommandBuffer,
        fence: vk::Fence,
    }

    /// A host-visible buffer that takes one texel per grid point.
    struct Probe {
        buffer: vk::Buffer,
        memory: vk::DeviceMemory,
        /// The mapped address (kept as a number so `Presenter` stays `Send`).
        ptr: usize,
    }

    /// The window and its swapchain.
    pub struct Presenter {
        shared: Arc<Shared>,
        thread: Mutex<Option<JoinHandle<()>>>,
        copy: Mutex<CopyState>,
        /// The brightness probe (`TESSERA_LIVE_PRESENT_TRACE=1` only).
        probe: Option<Probe>,
        hud: Option<Mutex<hud::HudStats>>,
        /// Bits of the last mean brightness (`u32::MAX` when none was measured).
        last_luma: AtomicU32,
        /// What the window thread reported when it came up.
        pub info: String,
    }

    fn range() -> vk::ImageSubresourceRange {
        vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1)
    }

    /// An image barrier with the same queue family on both sides.
    fn image_barrier(image: vk::Image, old: vk::ImageLayout, new: vk::ImageLayout, src: (vk::PipelineStageFlags2, vk::AccessFlags2), dst: (vk::PipelineStageFlags2, vk::AccessFlags2)) -> vk::ImageMemoryBarrier2<'static> {
        vk::ImageMemoryBarrier2::default()
            .src_stage_mask(src.0)
            .src_access_mask(src.1)
            .dst_stage_mask(dst.0)
            .dst_access_mask(dst.1)
            .old_layout(old)
            .new_layout(new)
            .image(image)
            .subresource_range(range())
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
    }

    /// True when a blit may read an image of `format` (colour, optimal tiling, blit source).
    fn blit_source_ok(gpu: &Gpu, format: vk::Format) -> bool {
        // SAFETY: a plain query on the live instance.
        let p = unsafe { gpu.instance.get_physical_device_format_properties(gpu.physical, format) };
        p.optimal_tiling_features.contains(vk::FormatFeatureFlags::BLIT_SRC | vk::FormatFeatureFlags::TRANSFER_SRC | vk::FormatFeatureFlags::TRANSFER_DST)
    }

    impl Presenter {
        /// Opens the window. Needs a device made with [`crate::device::GpuOptions::surface`] on a loader that has the
        /// extensions. Returns when the first swapchain exists, or with the reason it cannot.
        pub fn new(gpu: Arc<Gpu>, cfg: PresenterConfig) -> Result<Presenter, String> {
            if !crate::device::surface_enabled() {
                return Err("the Vulkan instance was made without the surface extensions (no VK_KHR_wayland_surface in the loader, or the window was not asked for)".into());
            }
            let target = match cfg.target {
                PresentTarget::OwnWaylandWindow { title, initial_size } => Target::Wayland { title, initial_size },
                PresentTarget::WineX11Drawable { drawable } => {
                    if drawable == 0 || drawable > u64::from(u32::MAX) {
                        return Err(format!("the X11 drawable {drawable:#x} is not a window id"));
                    }
                    Target::X { window: drawable as u32 }
                }
            };
            let mut hud = hud::HudStats::new(std::env::var("TESSERA_HUD").ok().as_deref());
            if let Some(stats) = hud.as_mut() {
                // The run name, the switches and the scale are read once, here.
                stats.configure(&|key| std::env::var(key).ok());
                stats.set_names(crate::drops::peek().map(|(name, _)| name), periodic::settle_sites().map(|(name, _)| name));
            }
            if let Some(stats) = hud.as_mut().filter(|stats| stats.full()) {
                stats.enable_memory_budget(&gpu);
            }
            let shared = Arc::new(Shared {
                gpu: gpu.clone(),
                stop: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                cur_w: AtomicU32::new(0),
                cur_h: AtomicU32::new(0),
                presented: AtomicU64::new(0),
                copies: AtomicU64::new(0),
                dropped: AtomicU64::new(0),
                resizes: AtomicU32::new(0),
                slots: Mutex::new(Slots { state: [SlotState::Free; 2], image: [None, None], latest: None }),
                wake: Condvar::new(),
                hud_bitmap: hud.as_ref().map(|_| Mutex::new(None)),
            });
            let (tx, rx) = mpsc::channel::<Result<String, String>>();
            let sh = shared.clone();
            let vsync = cfg.vsync;
            let thread = std::thread::Builder::new()
                .name("tessera-window".into())
                .spawn(move || {
                    let tx2 = tx.clone();
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| window_thread(sh.clone(), target, vsync, tx))).is_err() {
                        let _ = tx2.send(Err("the window thread panicked".into()));
                    }
                    // However the thread ends, nothing is shown from now on.
                    sh.closed.store(true, SeqCst);
                })
                .map_err(|e| format!("spawning the window thread: {e}"))?;
            let info = match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(Ok(info)) => info,
                Ok(Err(e)) => {
                    let _ = thread.join();
                    return Err(e);
                }
                Err(_) => {
                    shared.stop.store(true, SeqCst);
                    return Err("the window did not come up within 15 s".into());
                }
            };
            let (pool, cmd, fence) = {
                // SAFETY: the device is live; the objects are destroyed in `Drop`.
                unsafe {
                    let pool = gpu
                        .device
                        .create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(gpu.queue_family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None)
                        .map_err(|e| format!("command pool: {e}"))?;
                    let cmd = gpu.device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).map_err(|e| format!("command buffer: {e}"))?[0];
                    let fence = gpu.device.create_fence(&vk::FenceCreateInfo::default(), None).map_err(|e| format!("fence: {e}"))?;
                    (pool, cmd, fence)
                }
            };
            let probe = if present_trace_from(std::env::var("TESSERA_LIVE_PRESENT_TRACE").ok().as_deref()) { make_probe(&gpu) } else { None };
            Ok(Presenter { shared, thread: Mutex::new(Some(thread)), copy: Mutex::new(CopyState { pool, cmd, fence }), probe, hud: hud.map(Mutex::new), last_luma: AtomicU32::new(u32::MAX), info })
        }

        /// Called once per live present, including presents skipped by the window throttle.
        pub(crate) fn sample_hud(&self, planes: &[PlaneParams], engine: &Engine, totals: &Stats, acc: &FrameAcc, test_pattern: bool) {
            let Some(hud) = &self.hud else { return };
            let mut hud = hud.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let full = hud.full();
            let counts = if full {
                let stage = engine.world.stage_stats();
                // Same wall-time stage counters as the cost line.
                let stage_ns = [
                    stage.ns,
                    periodic::get(M::DescNs),
                    periodic::get(M::RecordNs),
                    periodic::get(M::FenceNs),
                    periodic::get(M::SubmitNs),
                ];
                let pending = acc.stats.as_ref();
                let total = |counter: fn(&Stats) -> u64| counter(totals) + pending.map_or(0, counter);
                // These are the draw opcodes counted in Stats::draws. A successful record
                // increments issued_of even if its indirect arguments had zero work.
                let dropped_draws = |s: &Stats| {
                    [Opcode::DrawInstanced, Opcode::DrawIndexedInstanced, Opcode::DispatchMesh,
                     Opcode::DispatchMeshX, Opcode::ExecuteIndirect]
                        .into_iter()
                        .map(|op| s.count_of(op).saturating_sub(s.issued_of(op)))
                        .sum()
                };
                let twins = crate::depth_twin::hud_counts();
                hud::Counters {
                    busy_ns: crate::stats::thread_cpu_ns(),
                    stage_ns,
                    fence_in_copy_ns: periodic::get(M::SettleInCopyNs),
                    gpu_ns: acc.gpu_ns,
                    draws: total(|s| s.draws),
                    dispatches: total(|s| s.dispatches),
                    dropped_draws: total(dropped_draws),
                    unready: total(|s| s.pipeline_unready),
                    slots_read: stage.read,
                    slots_changed: stage.read.saturating_sub(stage.unchanged),
                    drops: hud::Cells(crate::drops::peek().map(|(_, n)| n)),
                    settle_n: periodic::get(M::SettleN),
                    settle_ns: periodic::get(M::SettleNs),
                    sites: hud::Cells(periodic::settle_sites().map(|(_, n)| n)),
                    twins_made: twins.0,
                    twin_passes: twins.1,
                }
            } else {
                hud::Counters::default()
            };
            if !hud.record(now, counts) {
                return;
            }
            let render_size = planes.first().and_then(|plane| engine.objects.resource(plane.resource))
                .map(|resource| (resource.desc.width as u32, resource.desc.height))
                .or_else(|| (test_pattern && planes.first().is_none_or(|plane| plane.resource == tessera_proto::ObjectId::NULL)).then_some((1920, 1080)));
            // The live resource table removes texture definitions when their releases retire.
            let textures = if full {
                engine.objects.resources.values()
                    .filter(|r| matches!(r.desc.dimension, 2..=4) && r.desc.flags & 3 == 0)
                    .count()
            } else {
                0
            };
            let gpu = &self.shared.gpu;
            let info = hud::LiveInfo {
                render_size,
                window: (self.shared.cur_w.load(SeqCst), self.shared.cur_h.load(SeqCst)),
                device: &gpu.device_name,
                timestamped: gpu.timestamp_bits > 0,
                textures,
                shared_pool: full && engine.world.pool.shared_mirror(),
            };
            let bitmap = Arc::new(hud.paint(info, gpu));
            if let Some(mailbox) = &self.shared.hud_bitmap {
                *mailbox.lock().unwrap_or_else(|e| e.into_inner()) = Some(bitmap);
            }
        }

        /// Copies `src` (a colour image in the general layout whose writers the caller has waited for) into one of the
        /// presenter's images on the engine's queue and waits for the copy. The window thread shows it next. Never waits
        /// for the display.
        pub fn present_image(&self, src: vk::Image, size: (u32, u32), format: vk::Format) -> Result<PresentResult, String> {
            self.present_source(Source::Image(src), size, format)
        }

        /// Shows a picture of one colour, `size` pixels (the test pattern of the self-test: colours that cycle with the
        /// frame number prove that a window shows what the presenter makes).
        pub fn present_clear(&self, rgba: [f32; 4], size: (u32, u32)) -> Result<PresentResult, String> {
            self.present_source(Source::Clear(rgba), size, vk::Format::R8G8B8A8_UNORM)
        }

        fn present_source(&self, src: Source, size: (u32, u32), format: vk::Format) -> Result<PresentResult, String> {
            let sh = &self.shared;
            if sh.closed.load(SeqCst) {
                return Ok(PresentResult::Closed);
            }
            let gpu = &sh.gpu;
            if size.0 == 0 || size.1 == 0 || !blit_source_ok(gpu, format) {
                return Ok(PresentResult::Unsupported);
            }
            // Pick an image: a free one, else one that holds a picture nobody has shown (it is replaced).
            let idx = {
                let mut s = sh.slots.lock().unwrap_or_else(|e| e.into_inner());
                let pick = (0..2).find(|&i| s.state[i] == SlotState::Free).or_else(|| (0..2).find(|&i| s.state[i] == SlotState::Ready));
                let Some(i) = pick else {
                    sh.dropped.fetch_add(1, SeqCst);
                    return Ok(PresentResult::Dropped);
                };
                if s.state[i] == SlotState::Ready {
                    sh.dropped.fetch_add(1, SeqCst);
                    if s.latest == Some(i) {
                        s.latest = None;
                    }
                }
                s.state[i] = SlotState::Filling;
                i
            };
            let result = self.fill(idx, src, size, format);
            let mut s = sh.slots.lock().unwrap_or_else(|e| e.into_inner());
            match result {
                Ok(()) => {
                    s.state[idx] = SlotState::Ready;
                    s.latest = Some(idx);
                    sh.copies.fetch_add(1, SeqCst);
                    drop(s);
                    sh.wake.notify_all();
                    Ok(PresentResult::Shown)
                }
                Err(e) => {
                    s.state[idx] = SlotState::Free;
                    Err(e)
                }
            }
        }

        /// Makes sure slot `idx` holds an image of this size and format, then copies `src` into it.
        fn fill(&self, idx: usize, src: Source, size: (u32, u32), format: vk::Format) -> Result<(), String> {
            let gpu = &self.shared.gpu;
            let dev = &gpu.device;
            let (image, used) = {
                let mut s = self.shared.slots.lock().unwrap_or_else(|e| e.into_inner());
                let fits = s.image[idx].as_ref().is_some_and(|i| i.size == size && i.format == format);
                if !fits {
                    if let Some(old) = s.image[idx].take() {
                        // SAFETY: the slot is ours (Filling); the window thread does not use it, and the only submission
                        // that read it was waited for.
                        unsafe {
                            dev.destroy_image(old.image, None);
                            dev.free_memory(old.memory, None);
                        }
                    }
                    s.image[idx] = Some(make_slot_image(gpu, size, format)?);
                }
                let i = s.image[idx].as_ref().expect("made above");
                (i.image, i.used)
            };
            let c = self.copy.lock().unwrap_or_else(|e| e.into_inner());
            let t = (vk::PipelineStageFlags2::TRANSFER, vk::AccessFlags2::TRANSFER_WRITE);
            let r = (vk::PipelineStageFlags2::TRANSFER, vk::AccessFlags2::TRANSFER_READ);
            let none = (vk::PipelineStageFlags2::TOP_OF_PIPE, vk::AccessFlags2::empty());
            // SAFETY: recording on a command buffer of ours; both images are live; the queue is locked for the submit.
            unsafe {
                dev.reset_command_buffer(c.cmd, vk::CommandBufferResetFlags::empty()).map_err(|e| format!("reset: {e}"))?;
                dev.begin_command_buffer(c.cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).map_err(|e| format!("begin: {e}"))?;
                // What the engine wrote is made visible to the copy (the engine waited for its submissions; this is the
                // memory dependency).
                let mb = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
                let to_dst = [image_barrier(image, if used { vk::ImageLayout::TRANSFER_SRC_OPTIMAL } else { vk::ImageLayout::UNDEFINED }, vk::ImageLayout::TRANSFER_DST_OPTIMAL, if used { r } else { none }, t)];
                dev.cmd_pipeline_barrier2(c.cmd, &vk::DependencyInfo::default().memory_barriers(&mb).image_memory_barriers(&to_dst));
                let l = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
                let region = vk::ImageCopy::default().src_subresource(l).dst_subresource(l).extent(vk::Extent3D { width: size.0, height: size.1, depth: 1 });
                match src {
                    Source::Image(src) => dev.cmd_copy_image(c.cmd, src, vk::ImageLayout::GENERAL, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region]),
                    Source::Clear(rgba) => dev.cmd_clear_color_image(c.cmd, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: rgba }, &[range()]),
                }
                // The brightness probe reads the image handed to the copy, in the same submission: one texel per grid point.
                let probed = match (&src, &self.probe) {
                    (Source::Image(src), Some(p)) if luma_texel_bytes(format).is_some() => {
                        let regions: Vec<vk::BufferImageCopy> = luma_points(size)
                            .iter()
                            .enumerate()
                            .map(|(i, &(x, y))| {
                                vk::BufferImageCopy::default()
                                    .buffer_offset((i * LUMA_TEXEL_SLOT) as u64)
                                    .image_subresource(l)
                                    .image_offset(vk::Offset3D { x: x as i32, y: y as i32, z: 0 })
                                    .image_extent(vk::Extent3D { width: 1, height: 1, depth: 1 })
                            })
                            .collect();
                        if !regions.is_empty() {
                            dev.cmd_copy_image_to_buffer(c.cmd, *src, vk::ImageLayout::GENERAL, p.buffer, &regions);
                        }
                        regions.len()
                    }
                    _ => 0,
                };
                let to_src = [image_barrier(image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, t, r)];
                dev.cmd_pipeline_barrier2(c.cmd, &vk::DependencyInfo::default().image_memory_barriers(&to_src));
                dev.end_command_buffer(c.cmd).map_err(|e| format!("end: {e}"))?;
                let cmds = [c.cmd];
                {
                    let q = gpu.lock_queue();
                    dev.queue_submit(*q, &[vk::SubmitInfo::default().command_buffers(&cmds)], c.fence).map_err(|e| format!("copy submit: {e}"))?;
                }
                let waited = dev.wait_for_fences(&[c.fence], true, 5_000_000_000);
                let _ = dev.reset_fences(&[c.fence]);
                waited.map_err(|e| format!("copy wait: {e}"))?;
                // The fence is waited and the memory is coherent, so the texels can be read now.
                let luma = match (&self.probe, probed) {
                    (Some(p), n) if n > 0 => {
                        let raw = std::slice::from_raw_parts(p.ptr as *const u8, n * LUMA_TEXEL_SLOT);
                        mean_luma(format, raw)
                    }
                    _ => None,
                };
                self.last_luma.store(luma.map_or(u32::MAX, f32::to_bits), SeqCst);
            }
            if let Some(i) = self.shared.slots.lock().unwrap_or_else(|e| e.into_inner()).image[idx].as_mut() {
                i.used = true;
            }
            Ok(())
        }

        /// The mean brightness of the grid of the last image handed to the copy; `None` without the probe or for a
        /// format it does not decode.
        pub fn last_luma(&self) -> Option<f32> {
            match self.last_luma.load(SeqCst) {
                u32::MAX => None,
                b => Some(f32::from_bits(b)),
            }
        }

        /// What the window has done.
        pub fn state(&self) -> WindowState {
            let s = &self.shared;
            WindowState {
                closed: s.closed.load(SeqCst),
                size: (s.cur_w.load(SeqCst), s.cur_h.load(SeqCst)),
                presented: s.presented.load(SeqCst),
                copies: s.copies.load(SeqCst),
                dropped: s.dropped.load(SeqCst),
                resizes: s.resizes.load(SeqCst),
            }
        }

        /// Ends the window thread and frees what the presenter made.
        pub fn close(self) {
            drop(self);
        }
    }

    impl Drop for Presenter {
        fn drop(&mut self) {
            self.shared.stop.store(true, SeqCst);
            self.shared.wake.notify_all();
            if let Some(h) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = h.join();
            }
            let gpu = &self.shared.gpu;
            let c = self.copy.lock().unwrap_or_else(|e| e.into_inner());
            let mut s = self.shared.slots.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: the window thread has ended; the one submission that used these was waited for.
            unsafe {
                let _ = gpu.device.queue_wait_idle(*gpu.lock_queue());
                for slot in s.image.iter_mut().filter_map(Option::take) {
                    gpu.device.destroy_image(slot.image, None);
                    gpu.device.free_memory(slot.memory, None);
                }
                gpu.device.destroy_fence(c.fence, None);
                gpu.device.destroy_command_pool(c.pool, None);
                if let Some(p) = &self.probe {
                    gpu.device.destroy_buffer(p.buffer, None);
                    gpu.device.free_memory(p.memory, None);
                }
            }
        }
    }

    /// The probe buffer, mapped for good. `None` (and a line on stderr) when it cannot be made; the trace then says
    /// `luma=n/a`.
    fn make_probe(gpu: &Gpu) -> Option<Probe> {
        let dev = &gpu.device;
        let size = u64::from(LUMA_GRID.0 * LUMA_GRID.1) * LUMA_TEXEL_SLOT as u64;
        // SAFETY: plain creation on the live device; failures free what was made.
        unsafe {
            let buffer = dev.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_DST), None).ok()?;
            let req = dev.get_buffer_memory_requirements(buffer);
            let want = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let made = gpu.find_memory_type(req.memory_type_bits, want, vk::MemoryPropertyFlags::empty()).and_then(|ty| {
                let memory = dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None).ok()?;
                let ptr = dev.bind_buffer_memory(buffer, memory, 0).ok().and_then(|()| dev.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).ok());
                match ptr {
                    Some(p) => Some(Probe { buffer, memory, ptr: p as usize }),
                    None => {
                        dev.free_memory(memory, None);
                        None
                    }
                }
            });
            if made.is_none() {
                dev.destroy_buffer(buffer, None);
                eprintln!("tessera-present: the brightness probe buffer could not be made; luma=n/a");
            }
            made
        }
    }

    fn make_slot_image(gpu: &Gpu, size: (u32, u32), format: vk::Format) -> Result<SlotImage, String> {
        let dev = &gpu.device;
        // SAFETY: plain creation on the live device; failures free what was made.
        unsafe {
            let image = dev
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D { width: size.0, height: size.1, depth: 1 })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .map_err(|e| format!("vkCreateImage {}x{}: {e}", size.0, size.1))?;
            let req = dev.get_image_memory_requirements(image);
            let Some(ty) = gpu.find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::empty()) else {
                dev.destroy_image(image, None);
                return Err("no device-local memory type for the window's image".into());
            };
            let memory = match dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None) {
                Ok(m) => m,
                Err(e) => {
                    dev.destroy_image(image, None);
                    return Err(format!("vkAllocateMemory for the window's image: {e}"));
                }
            };
            if let Err(e) = dev.bind_image_memory(image, memory, 0) {
                dev.destroy_image(image, None);
                dev.free_memory(memory, None);
                return Err(format!("vkBindImageMemory: {e}"));
            }
            Ok(SlotImage { image, memory, size, format, used: false })
        }
    }

    /// Everything of the swapchain that the window thread owns.
    struct Chain {
        entry: Entry,
        surf: khr::surface::Instance,
        sc: khr::swapchain::Device,
        surface: vk::SurfaceKHR,
        swapchain: vk::SwapchainKHR,
        images: Vec<vk::Image>,
        extent: vk::Extent2D,
        format: vk::SurfaceFormatKHR,
        mode: vk::PresentModeKHR,
        pool: vk::CommandPool,
        cmd: vk::CommandBuffer,
        acquire: vk::Semaphore,
        render: Vec<vk::Semaphore>,
        fence: vk::Fence,
        hud: Option<HudOverlay>,
        hud_can_draw: bool,
    }

    impl Chain {
        fn wait_idle(&self, gpu: &Gpu) {
            // Only the queue: a device-wide wait would need every queue externally synchronised.
            // SAFETY: the queue is locked while it is waited for.
            unsafe {
                let q = gpu.lock_queue();
                let _ = gpu.device.queue_wait_idle(*q);
            }
        }

        /// (Re)creates the swapchain for a window of about `want` pixels.
        fn make_swapchain(&mut self, gpu: &Gpu, want: (u32, u32)) -> Result<(), String> {
            self.wait_idle(gpu);
            // SAFETY: the surface and the device are live; the old swapchain is retired by the creation and destroyed after.
            unsafe {
                let caps = self.surf.get_physical_device_surface_capabilities(gpu.physical, self.surface).map_err(|e| e.to_string())?;
                let extent = if caps.current_extent.width == u32::MAX {
                    vk::Extent2D {
                        width: want.0.clamp(caps.min_image_extent.width.max(1), caps.max_image_extent.width.max(1)),
                        height: want.1.clamp(caps.min_image_extent.height.max(1), caps.max_image_extent.height.max(1)),
                    }
                } else {
                    caps.current_extent
                };
                let mut usage = vk::ImageUsageFlags::TRANSFER_DST;
                // A layer that draws on the swapchain image (an overlay) may need to render to it.
                if caps.supported_usage_flags.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT) {
                    usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
                }
                let count = caps.min_image_count.max(3).min(if caps.max_image_count == 0 { u32::MAX } else { caps.max_image_count });
                let old = self.swapchain;
                let sc = self
                    .sc
                    .create_swapchain(
                        &vk::SwapchainCreateInfoKHR::default()
                            .surface(self.surface)
                            .min_image_count(count)
                            .image_format(self.format.format)
                            .image_color_space(self.format.color_space)
                            .image_extent(extent)
                            .image_array_layers(1)
                            .image_usage(usage)
                            .pre_transform(caps.current_transform)
                            .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                            .present_mode(self.mode)
                            .clipped(true)
                            .old_swapchain(old),
                        None,
                    )
                    .map_err(|e| format!("vkCreateSwapchainKHR {}x{}: {e}", extent.width, extent.height))?;
                if let Some(hud) = &mut self.hud {
                    hud.clear_views();
                }
                self.hud_can_draw = usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT);
                if old != vk::SwapchainKHR::null() {
                    self.sc.destroy_swapchain(old, None);
                }
                for s in self.render.drain(..) {
                    gpu.device.destroy_semaphore(s, None);
                }
                self.swapchain = sc;
                self.images = self.sc.get_swapchain_images(sc).map_err(|e| e.to_string())?;
                for _ in &self.images {
                    self.render.push(gpu.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).map_err(|e| e.to_string())?);
                }
                self.extent = extent;
            }
            Ok(())
        }

        /// Shows the picture in `src` (in `TRANSFER_SRC_OPTIMAL`, `size`). `Ok(true)` when the swapchain must be recreated,
        /// `Ok(false)` otherwise; `Err` ends the window.
        fn frame(&mut self, shared: &Shared, src: vk::Image, size: (u32, u32), shown: &mut bool) -> Result<bool, String> {
            let gpu = &shared.gpu;
            let dev = &gpu.device;
            // SAFETY: all objects are ours and live; submit and present hold the queue lock.
            unsafe {
                let (idx, suboptimal) = match self.sc.acquire_next_image(self.swapchain, 250_000_000, self.acquire, vk::Fence::null()) {
                    Ok(v) => v,
                    Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(true),
                    Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => return Ok(false),
                    Err(e) => return Err(format!("acquire: {e}")),
                };
                let dst = self.images[idx as usize];
                dev.reset_command_buffer(self.cmd, vk::CommandBufferResetFlags::empty()).map_err(|e| e.to_string())?;
                dev.begin_command_buffer(self.cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).map_err(|e| e.to_string())?;
                let t = (vk::PipelineStageFlags2::TRANSFER, vk::AccessFlags2::TRANSFER_WRITE);
                let none = (vk::PipelineStageFlags2::TOP_OF_PIPE, vk::AccessFlags2::empty());
                let end = (vk::PipelineStageFlags2::BOTTOM_OF_PIPE, vk::AccessFlags2::empty());
                let b = [image_barrier(dst, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, none, t)];
                dev.cmd_pipeline_barrier2(self.cmd, &vk::DependencyInfo::default().image_memory_barriers(&b));
                let (x0, y0, w, h) = letterbox(size, (self.extent.width, self.extent.height));
                if w != self.extent.width as i32 || h != self.extent.height as i32 {
                    dev.cmd_clear_color_image(self.cmd, dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] }, &[range()]);
                    let mb = [vk::MemoryBarrier2::default().src_stage_mask(vk::PipelineStageFlags2::TRANSFER).src_access_mask(vk::AccessFlags2::TRANSFER_WRITE).dst_stage_mask(vk::PipelineStageFlags2::TRANSFER).dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)];
                    dev.cmd_pipeline_barrier2(self.cmd, &vk::DependencyInfo::default().memory_barriers(&mb));
                }
                let l = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
                let blit = vk::ImageBlit::default()
                    .src_subresource(l)
                    .dst_subresource(l)
                    .src_offsets([vk::Offset3D { x: 0, y: 0, z: 0 }, vk::Offset3D { x: size.0 as i32, y: size.1 as i32, z: 1 }])
                    .dst_offsets([vk::Offset3D { x: x0, y: y0, z: 0 }, vk::Offset3D { x: x0 + w, y: y0 + h, z: 1 }]);
                dev.cmd_blit_image(self.cmd, src, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[blit], vk::Filter::LINEAR);
                let cmd = self.cmd;
                let overlay = shared.hud_bitmap.as_ref().and_then(|mailbox| self.prepare_hud(gpu, mailbox, dst));
                let to_present = if let Some((hud, view, rect)) = overlay {
                    let colour = (
                        vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                        vk::AccessFlags2::COLOR_ATTACHMENT_READ | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                    );
                    let b = [image_barrier(dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, t, colour)];
                    dev.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&b));
                    hud.draw(cmd, view, rect);
                    let writers = (t.0 | colour.0, t.1 | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE);
                    image_barrier(dst, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::PRESENT_SRC_KHR, writers, end)
                } else {
                    image_barrier(dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::PRESENT_SRC_KHR, t, end)
                };
                let b = [to_present];
                dev.cmd_pipeline_barrier2(self.cmd, &vk::DependencyInfo::default().image_memory_barriers(&b));
                dev.end_command_buffer(self.cmd).map_err(|e| e.to_string())?;
                let waits = [self.acquire];
                let stages = [vk::PipelineStageFlags::TRANSFER];
                let sigs = [self.render[idx as usize]];
                let cmds = [self.cmd];
                let chains = [self.swapchain];
                let idxs = [idx];
                let presented = {
                    let q = gpu.lock_queue();
                    dev.queue_submit(*q, &[vk::SubmitInfo::default().wait_semaphores(&waits).wait_dst_stage_mask(&stages).command_buffers(&cmds).signal_semaphores(&sigs)], self.fence).map_err(|e| format!("blit submit: {e}"))?;
                    self.sc.queue_present(*q, &vk::PresentInfoKHR::default().wait_semaphores(&sigs).swapchains(&chains).image_indices(&idxs))
                };
                dev.wait_for_fences(&[self.fence], true, 5_000_000_000).map_err(|e| format!("blit wait: {e}"))?;
                dev.reset_fences(&[self.fence]).map_err(|e| e.to_string())?;
                match presented {
                    Ok(sub2) => {
                        *shown = true;
                        Ok(suboptimal || sub2)
                    }
                    Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(true),
                    Err(e) => Err(format!("present: {e}")),
                }
            }
        }

        fn prepare_hud(
            &mut self, gpu: &Arc<Gpu>, mailbox: &Mutex<Option<Arc<hud::Bitmap>>>, dst: vk::Image,
        ) -> Option<(&mut HudOverlay, vk::ImageView, vk::Rect2D)> {
            if !self.hud_can_draw {
                return None;
            }
            let bitmap = mailbox.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
            let rect = hud_rect(&bitmap, self.extent)?;
            let prepared = (|| {
                if self.hud.is_none() {
                    self.hud = Some(HudOverlay::new(gpu.clone(), self.format.format)?);
                }
                self.hud.as_mut().expect("overlay was made").prepare(dst, bitmap)
            })();
            match prepared {
                Ok(view) => Some((self.hud.as_mut().expect("overlay was prepared"), view, rect)),
                Err(e) => {
                    eprintln!("tessera-hud: overlay unavailable: {e}");
                    self.hud = None;
                    self.hud_can_draw = false;
                    None
                }
            }
        }

        /// Releases the swapchain and the surface (the window is gone or the thread ends).
        fn release_surface(&mut self, gpu: &Gpu) {
            self.wait_idle(gpu);
            self.hud = None;
            // SAFETY: the queue is idle; nothing uses the swapchain.
            unsafe {
                if self.swapchain != vk::SwapchainKHR::null() {
                    self.sc.destroy_swapchain(self.swapchain, None);
                    self.swapchain = vk::SwapchainKHR::null();
                }
                if self.surface != vk::SurfaceKHR::null() {
                    self.surf.destroy_surface(self.surface, None);
                    self.surface = vk::SurfaceKHR::null();
                }
            }
            self.images.clear();
        }

        fn destroy(&mut self, gpu: &Gpu) {
            self.release_surface(gpu);
            // SAFETY: the queue is idle; these are ours.
            unsafe {
                for s in self.render.drain(..) {
                    gpu.device.destroy_semaphore(s, None);
                }
                gpu.device.destroy_semaphore(self.acquire, None);
                gpu.device.destroy_fence(self.fence, None);
                gpu.device.destroy_command_pool(self.pool, None);
            }
            let _ = &self.entry;
        }
    }

    /// The panel is drawn at the size that suits the window (`hud::half_steps`) and shown 1:1, so its text stays sharp. Only a
    /// window too small for it scales it down.
    fn hud_rect(bitmap: &hud::Bitmap, window: vk::Extent2D) -> Option<vk::Rect2D> {
        let margin = (window.height / 100).max(8);
        let (left, top) = (margin, margin);
        let width = window.width.checked_sub(left * 2)?;
        let height = window.height.checked_sub(top * 2)?;
        let scale = 1.0f64
            .min(f64::from(width) / f64::from(bitmap.width))
            .min(f64::from(height) / f64::from(bitmap.height));
        let width = (f64::from(bitmap.width) * scale).round() as u32;
        let height = (f64::from(bitmap.height) * scale).round() as u32;
        (width > 0 && height > 0).then_some(vk::Rect2D {
            offset: vk::Offset2D { x: left as i32, y: top as i32 },
            extent: vk::Extent2D { width, height },
        })
    }

    /// What the window thread shows on.
    enum Target {
        Wayland { title: String, initial_size: (u32, u32) },
        X { window: u32 },
    }

    /// The Wayland side of a window of our own.
    struct Wl {
        conn: Connection,
        queue: EventQueue<App>,
        app: App,
        surface: wl_surface::WlSurface,
        top: xdg_toplevel::XdgToplevel,
        _xs: xdg_surface::XdgSurface,
    }

    fn wayland_setup(title: &str) -> Result<Wl, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("connect to the Wayland compositor: {e} (WAYLAND_DISPLAY={:?} XDG_RUNTIME_DIR={:?})", std::env::var("WAYLAND_DISPLAY"), std::env::var("XDG_RUNTIME_DIR")))?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut app = App::default();
        conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut app).map_err(|e| e.to_string())?;
        let comp = app.compositor.clone().ok_or("the compositor has no wl_compositor")?;
        let wm = app.wm.clone().ok_or("the compositor has no xdg_wm_base")?;
        let surface = comp.create_surface(&qh, ());
        let xs = wm.get_xdg_surface(&surface, &qh, ());
        let top = xs.get_toplevel(&qh, ());
        top.set_title(title.to_string());
        top.set_app_id("tessera".into());
        surface.commit();
        let t = Instant::now();
        while !app.configured {
            if t.elapsed() > Duration::from_secs(5) {
                return Err("no xdg configure within 5 s".into());
            }
            queue.blocking_dispatch(&mut app).map_err(|e| e.to_string())?;
        }
        Ok(Wl { conn, queue, app, surface, top, _xs: xs })
    }

    /// xcb through `dlopen`: our own connection to the X server (`DISPLAY` of the unix side). No Xlib, so no error handler
    /// shared with Wine's winex11 (see the module comment).
    mod xcb {
        use std::ffi::{c_char, c_int, c_void};

        type Connect = unsafe extern "C" fn(*const c_char, *mut c_int) -> *mut c_void;
        type Disconnect = unsafe extern "C" fn(*mut c_void);
        type HasError = unsafe extern "C" fn(*mut c_void) -> c_int;
        type GetGeometry = unsafe extern "C" fn(*mut c_void, u32) -> Cookie;
        type GeometryReply = unsafe extern "C" fn(*mut c_void, Cookie, *mut *mut c_void) -> *mut Geometry;

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Cookie {
            sequence: u32,
        }

        /// `xcb_get_geometry_reply_t`.
        #[repr(C)]
        struct Geometry {
            response_type: u8,
            depth: u8,
            sequence: u16,
            length: u32,
            root: u32,
            x: i16,
            y: i16,
            width: u16,
            height: u16,
            border_width: u16,
            pad: [u8; 2],
        }

        /// What `GetGeometry` on the window said.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Geom {
            /// The window exists and is this big.
            Size(u32, u32),
            /// The server answered with an error (no such window): the window is gone.
            Gone,
            /// The connection broke.
            Broken,
        }

        pub struct Xcb {
            conn: *mut c_void,
            disconnect: Disconnect,
            get_geometry: GetGeometry,
            reply: GeometryReply,
            has_error: HasError,
        }

        // SAFETY: the connection is used by the window thread only; the struct moves into that thread once.
        unsafe impl Send for Xcb {}

        fn sym<T: Copy>(lib: *mut c_void, name: &std::ffi::CStr) -> Result<T, String> {
            // SAFETY: a plain lookup; `T` is the function pointer type of the symbol (checked by the call sites' types).
            let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
            if p.is_null() {
                return Err(format!("libxcb.so.1 has no {}", name.to_string_lossy()));
            }
            // SAFETY: `T` is a pointer-sized function pointer type.
            Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
        }

        impl Xcb {
            pub fn connect() -> Result<Xcb, String> {
                // SAFETY: dlopen of a system library by name; the handle is never closed (the library stays loaded).
                let lib = unsafe { libc::dlopen(c"libxcb.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
                if lib.is_null() {
                    return Err("cannot load libxcb.so.1".into());
                }
                let connect: Connect = sym(lib, c"xcb_connect")?;
                let disconnect: Disconnect = sym(lib, c"xcb_disconnect")?;
                let has_error: HasError = sym(lib, c"xcb_connection_has_error")?;
                let get_geometry: GetGeometry = sym(lib, c"xcb_get_geometry")?;
                let reply: GeometryReply = sym(lib, c"xcb_get_geometry_reply")?;
                let mut screen: c_int = 0;
                // SAFETY: a null name takes `DISPLAY`; `screen` is writable.
                let conn = unsafe { connect(std::ptr::null(), &mut screen) };
                if conn.is_null() {
                    return Err("xcb_connect returned no connection".into());
                }
                // SAFETY: `conn` is the connection just made.
                let err = unsafe { has_error(conn) };
                if err != 0 {
                    // SAFETY: the connection exists (it is in the error state).
                    unsafe { disconnect(conn) };
                    return Err(format!("xcb_connect: connection error {err} (DISPLAY={:?})", std::env::var("DISPLAY")));
                }
                Ok(Xcb { conn, disconnect, get_geometry, reply, has_error })
            }

            pub fn raw(&self) -> *mut c_void {
                self.conn
            }

            /// The window's size, or that it is gone. An error reply is read here and freed; nothing else sees it.
            pub fn geometry(&self, window: u32) -> Geom {
                // SAFETY: the connection is live; the cookie belongs to it; a reply and an error are malloc'ed and freed here.
                unsafe {
                    if (self.has_error)(self.conn) != 0 {
                        return Geom::Broken;
                    }
                    let cookie = (self.get_geometry)(self.conn, window);
                    let mut err: *mut c_void = std::ptr::null_mut();
                    let r = (self.reply)(self.conn, cookie, &mut err);
                    if !err.is_null() {
                        libc::free(err);
                    }
                    if r.is_null() {
                        return if (self.has_error)(self.conn) != 0 { Geom::Broken } else { Geom::Gone };
                    }
                    let g = Geom::Size(u32::from((*r).width), u32::from((*r).height));
                    libc::free(r.cast());
                    g
                }
            }
        }

        impl Drop for Xcb {
            fn drop(&mut self) {
                // SAFETY: the connection is ours and nothing uses it any more (the Vulkan surface was destroyed first).
                unsafe { (self.disconnect)(self.conn) };
            }
        }
    }

    /// True when the loader answers `vkCreateXcbSurfaceKHR` for this instance, that is when the instance was made with
    /// `VK_KHR_xcb_surface` (the loader hands out WSI entry points only for enabled extensions).
    fn xcb_surface_available(entry: &Entry, gpu: &Gpu) -> bool {
        // SAFETY: a plain lookup on the live instance.
        unsafe { entry.get_instance_proc_addr(gpu.instance.handle(), c"vkCreateXcbSurfaceKHR".as_ptr()).is_some() }
    }

    /// Makes the swapchain-independent objects of a window for `surface_vk` (`info` says what was chosen).
    fn make_chain(gpu: &Gpu, entry: Entry, surf: khr::surface::Instance, surface_vk: vk::SurfaceKHR, vsync: bool) -> Result<(Chain, String), String> {
        let fail = |chain_surface: vk::SurfaceKHR, e: String| -> String {
            // SAFETY: the surface was just made and nothing else uses it.
            unsafe { surf.destroy_surface(chain_surface, None) };
            e
        };
        // SAFETY: plain queries on live objects.
        let (fmts, modes, supported) = unsafe {
            (
                surf.get_physical_device_surface_formats(gpu.physical, surface_vk),
                surf.get_physical_device_surface_present_modes(gpu.physical, surface_vk),
                surf.get_physical_device_surface_support(gpu.physical, gpu.queue_family, surface_vk),
            )
        };
        if !supported.unwrap_or(false) {
            return Err(fail(surface_vk, format!("the queue family {} of the renderer's device cannot present to this surface", gpu.queue_family)));
        }
        let fmts = fmts.map_err(|e| fail(surface_vk, format!("surface formats: {e}")))?;
        let modes = modes.map_err(|e| fail(surface_vk, format!("present modes: {e}")))?;
        if fmts.is_empty() {
            return Err(fail(surface_vk, "the surface reports no formats".into()));
        }
        // UNORM keeps the bytes as they are; an sRGB format would re-encode them.
        let format = *fmts.iter().find(|f| f.format == vk::Format::B8G8R8A8_UNORM).or_else(|| fmts.iter().find(|f| f.format == vk::Format::R8G8B8A8_UNORM)).unwrap_or(&fmts[0]);
        let mode = if vsync {
            vk::PresentModeKHR::FIFO
        } else if modes.contains(&vk::PresentModeKHR::MAILBOX) {
            vk::PresentModeKHR::MAILBOX
        } else if modes.contains(&vk::PresentModeKHR::IMMEDIATE) {
            vk::PresentModeKHR::IMMEDIATE
        } else {
            vk::PresentModeKHR::FIFO
        };
        // SAFETY: plain creation on the live device.
        let (pool, cmd, acquire, fence) = unsafe {
            let pool = gpu.device.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(gpu.queue_family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None).map_err(|e| fail(surface_vk, e.to_string()))?;
            let cmd = gpu.device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).map_err(|e| fail(surface_vk, e.to_string()))?[0];
            let acquire = gpu.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).map_err(|e| fail(surface_vk, e.to_string()))?;
            let fence = gpu.device.create_fence(&vk::FenceCreateInfo::default(), None).map_err(|e| fail(surface_vk, e.to_string()))?;
            (pool, cmd, acquire, fence)
        };
        let info = format!("surface format {} (of {} reported), present mode {} (of {} modes)", format.format.as_raw(), fmts.len(), mode.as_raw(), modes.len());
        let sc = khr::swapchain::Device::new(&gpu.instance, &gpu.device);
        Ok((Chain { entry, surf, sc, surface: surface_vk, swapchain: vk::SwapchainKHR::null(), images: vec![], extent: vk::Extent2D::default(), format, mode, pool, cmd, acquire, render: vec![], fence, hud: None, hud_can_draw: false }, info))
    }

    /// How often the X window's existence and size are asked for.
    const X_POLL: Duration = Duration::from_millis(100);

    fn window_thread(shared: Arc<Shared>, target: Target, vsync: bool, ready: mpsc::Sender<Result<String, String>>) {
        let gpu = shared.gpu.clone();
        let t0 = Instant::now();
        let (title, initial, x_window) = match &target {
            Target::Wayland { title, initial_size } => (title.clone(), *initial_size, None),
            Target::X { window } => (String::new(), (0, 0), Some(*window)),
        };
        // One of the two is set.
        let setup = || -> Result<(Option<Wl>, Option<xcb::Xcb>), String> {
            match x_window {
                None => Ok((Some(wayland_setup(&title)?), None)),
                Some(_) => Ok((None, Some(xcb::Xcb::connect()?))),
            }
        };
        let (mut wl, mut xc) = match setup() {
            Ok(v) => v,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        let configured_after = t0.elapsed();
        let made = (|| -> Result<(Chain, String), String> {
            // SAFETY: loading the loader again returns the library the instance came from.
            let entry = unsafe { Entry::load() }.map_err(|e| format!("load libvulkan: {e}"))?;
            let surf = khr::surface::Instance::new(&entry, &gpu.instance);
            let surface_vk = if let (Some(w), Some(x)) = (x_window, xc.as_ref()) {
                if !xcb_surface_available(&entry, &gpu) {
                    return Err("the Vulkan instance was made without VK_KHR_xcb_surface (the surface extension list in device.rs lacks it; see docs/research/27-one-window.md)".into());
                }
                if let xcb::Geom::Gone | xcb::Geom::Broken = x.geometry(w) {
                    return Err(format!("the X window {w:#x} does not exist on the X server of this process (DISPLAY={:?})", std::env::var("DISPLAY")));
                }
                // SAFETY: the connection stays alive on this thread until after the surface is destroyed.
                unsafe {
                    khr::xcb_surface::Instance::new(&entry, &gpu.instance)
                        .create_xcb_surface(&vk::XcbSurfaceCreateInfoKHR::default().connection(x.raw()).window(w), None)
                        .map_err(|e| format!("vkCreateXcbSurfaceKHR: {e}"))?
                }
            } else if let Some(w) = wl.as_ref() {
                // SAFETY: the display and the surface pointers belong to the connection that stays alive on this thread.
                unsafe {
                    khr::wayland_surface::Instance::new(&entry, &gpu.instance)
                        .create_wayland_surface(&vk::WaylandSurfaceCreateInfoKHR::default().display(w.conn.backend().display_ptr() as *mut c_void).surface(w.surface.id().as_ptr() as *mut c_void), None)
                        .map_err(|e| format!("vkCreateWaylandSurfaceKHR: {e}"))?
                }
            } else {
                return Err("no window system".into());
            };
            make_chain(&gpu, entry, surf, surface_vk, vsync)
        })();
        let (mut chain, info) = match made {
            Ok(v) => v,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        let (mut want, kind) = match (&wl, &xc, x_window) {
            (Some(w), _, _) => ((if w.app.want_w > 0 { w.app.want_w } else { initial.0 }, if w.app.want_h > 0 { w.app.want_h } else { initial.1 }), "own Wayland window"),
            (_, Some(x), Some(win)) => (if let xcb::Geom::Size(w, h) = x.geometry(win) { (w, h) } else { (0, 0) }, "X11 drawable of the title's window"),
            _ => ((0, 0), "?"),
        };
        if let Err(e) = chain.make_swapchain(&gpu, want) {
            chain.destroy(&gpu);
            let _ = ready.send(Err(e));
            return;
        }
        shared.cur_w.store(chain.extent.width, SeqCst);
        shared.cur_h.store(chain.extent.height, SeqCst);
        let _ = ready.send(Ok(format!(
            "window up ({kind}): {info}; configured after {configured_after:?}; swapchain {}x{} x{} images; WAYLAND_DISPLAY={:?} DISPLAY={:?}",
            chain.extent.width,
            chain.extent.height,
            chain.images.len(),
            std::env::var("WAYLAND_DISPLAY").ok(),
            std::env::var("DISPLAY").ok()
        )));

        let mut alive = true;
        let mut recreate = false;
        let mut last_picture: Option<usize> = None;
        let mut reshow = false;
        let mut last_poll = Instant::now();
        let mut x_size = want;
        while !shared.stop.load(SeqCst) {
            let mut gone = false;
            if let Some(w) = wl.as_mut() {
                pump(&mut w.queue, &mut w.app);
                gone = w.app.closed;
            } else if let (Some(x), Some(win)) = (xc.as_ref(), x_window)
                && alive
                && last_poll.elapsed() >= X_POLL
            {
                last_poll = Instant::now();
                match x.geometry(win) {
                    xcb::Geom::Size(w, h) => x_size = (w, h),
                    xcb::Geom::Gone | xcb::Geom::Broken => gone = true,
                }
            }
            if gone && alive {
                alive = false;
                shared.closed.store(true, SeqCst);
                eprintln!("tessera-window: the window is gone (closed or destroyed); the window is released, the renderer goes on without it");
                chain.release_surface(&gpu);
                if let Some(w) = wl.as_mut() {
                    w.top.destroy();
                    w.surface.destroy();
                    let _ = w.queue.flush();
                }
            }
            if !alive {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            let new_want = match wl.as_ref() {
                Some(w) => (if w.app.want_w > 0 { w.app.want_w } else { want.0 }, if w.app.want_h > 0 { w.app.want_h } else { want.1 }),
                None => x_size,
            };
            if new_want.0 == 0 || new_want.1 == 0 {
                // A window of no size (minimised, or being made): nothing is shown until it has one.
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if new_want != want || recreate {
                want = new_want;
                recreate = false;
                if let Err(e) = chain.make_swapchain(&gpu, want) {
                    eprintln!("tessera-window: resize failed: {e}; the window is released");
                    shared.closed.store(true, SeqCst);
                    alive = false;
                    chain.release_surface(&gpu);
                    continue;
                }
                if (chain.extent.width, chain.extent.height) != (shared.cur_w.load(SeqCst), shared.cur_h.load(SeqCst)) {
                    shared.resizes.fetch_add(1, SeqCst);
                }
                shared.cur_w.store(chain.extent.width, SeqCst);
                shared.cur_h.store(chain.extent.height, SeqCst);
                // The new swapchain shows nothing until a picture is presented again.
                reshow = last_picture.is_some();
            }
            // The newest picture that is ready, or the last one again after a resize.
            let pick = {
                let mut s = shared.slots.lock().unwrap_or_else(|e| e.into_inner());
                if s.latest.is_none() && !reshow {
                    let _ = shared.wake.wait_timeout(s, Duration::from_millis(4));
                    None
                } else {
                    match s.latest.take() {
                        Some(i) if s.state[i] == SlotState::Ready => {
                            s.state[i] = SlotState::Showing;
                            Some((i, true))
                        }
                        _ => last_picture.filter(|&i| s.state[i] == SlotState::Free && s.image[i].as_ref().is_some_and(|x| x.used)).map(|i| {
                            s.state[i] = SlotState::Showing;
                            (i, false)
                        }),
                    }
                }
            };
            let Some((i, fresh)) = pick else {
                reshow = false;
                continue;
            };
            let (image, size) = {
                let s = shared.slots.lock().unwrap_or_else(|e| e.into_inner());
                let x = s.image[i].as_ref().expect("a ready slot has an image");
                (x.image, x.size)
            };
            let mut shown = false;
            let r = chain.frame(&shared, image, size, &mut shown);
            shared.slots.lock().unwrap_or_else(|e| e.into_inner()).state[i] = SlotState::Free;
            match r {
                Ok(re) => {
                    recreate |= re;
                    if shown {
                        shared.presented.fetch_add(1, SeqCst);
                        last_picture = Some(i);
                        reshow = false;
                    } else if fresh {
                        // The acquire timed out: the picture is not lost, the next try takes the newest.
                        let mut s = shared.slots.lock().unwrap_or_else(|e| e.into_inner());
                        if s.latest.is_none() && s.state[i] == SlotState::Free {
                            s.state[i] = SlotState::Ready;
                            s.latest = Some(i);
                        }
                    }
                }
                Err(e) => {
                    // `ERROR_SURFACE_LOST_KHR` is what a destroyed X window gives; anything else ends the window as well.
                    eprintln!("tessera-window: frame error: {e}; the window is released");
                    shared.closed.store(true, SeqCst);
                    alive = false;
                    chain.release_surface(&gpu);
                }
            }
        }
        chain.destroy(&gpu);
        // The Vulkan surface is gone; now the connections.
        if let Some(w) = wl.take() {
            drop(w.top);
            drop(w.conn);
        }
        drop(xc.take());
    }
}

#[cfg(feature = "window")]
pub use imp::Presenter;

/// Without the `window` feature there is no window: `new` says so and the live engine goes on without one.
#[cfg(not(feature = "window"))]
pub struct Presenter {
    /// Why there is none.
    pub info: String,
}

#[cfg(not(feature = "window"))]
impl Presenter {
    /// Always fails: this build has no window.
    pub fn new(_: Arc<Gpu>, _: PresenterConfig) -> Result<Presenter, String> {
        Err("tessera-render was built without the `window` feature".into())
    }

    /// Never reached (there is no value of this type).
    pub fn present_image(&self, _: ash::vk::Image, _: (u32, u32), _: ash::vk::Format) -> Result<PresentResult, String> {
        Ok(PresentResult::Closed)
    }

    /// Never reached (there is no value of this type).
    pub fn present_clear(&self, _: [f32; 4], _: (u32, u32)) -> Result<PresentResult, String> {
        Ok(PresentResult::Closed)
    }

    /// Never reached (there is no value of this type).
    pub fn last_luma(&self) -> Option<f32> {
        None
    }

    pub(crate) fn sample_hud(&self, _: &[tessera_proto::queue::PlaneParams], _: &crate::submit::Engine, _: &crate::stats::Stats, _: &crate::submit::FrameAcc, _: bool) {}

    /// Nothing happened.
    pub fn state(&self) -> WindowState {
        WindowState { closed: true, ..WindowState::default() }
    }

    /// Nothing to end.
    pub fn close(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_letterbox_keeps_the_aspect_ratio_and_centres_the_picture() {
        // A 16:9 picture in a 16:9 window fills it.
        assert_eq!(letterbox((3840, 2160), (1280, 720)), (0, 0, 1280, 720));
        // In a window that is taller: bars above and below.
        assert_eq!(letterbox((3840, 2160), (1280, 1000)), (0, 140, 1280, 720));
        // In a window that is wider: bars left and right.
        assert_eq!(letterbox((3840, 2160), (1600, 720)), (160, 0, 1280, 720));
        // Degenerate sizes do not divide by zero.
        assert_eq!(letterbox((0, 0), (10, 10)), (0, 0, 1, 1));
        assert_eq!(letterbox((10, 10), (0, 5)), (0, 0, 1, 1));
        // A tiny window still gets at least one pixel.
        let (_, _, w, h) = letterbox((3840, 2160), (1, 1));
        assert!(w >= 1 && h >= 1);
    }

    #[test]
    fn the_first_picture_window_is_titled_tessera() {
        let c = PresenterConfig::first_picture();
        match c.target {
            PresentTarget::OwnWaylandWindow { title, initial_size } => {
                assert_eq!(title, "tessera");
                assert_eq!(initial_size, (1280, 720));
            }
            PresentTarget::WineX11Drawable { .. } => panic!("the first picture uses the own window"),
        }
    }
    #[test]
    fn the_trace_switch_is_on_only_for_one() {
        assert!(!present_trace_from(None));
        assert!(!present_trace_from(Some("0")));
        assert!(!present_trace_from(Some("yes")));
        assert!(present_trace_from(Some("1")));
        assert!(present_trace_from(Some(" 1\n")));
    }

    #[test]
    fn the_grid_has_144_points_inside_the_picture() {
        let p = luma_points((1920, 1080));
        assert_eq!(p.len(), 144);
        assert_eq!(p[0], (60, 60));
        assert_eq!(p[143], (1860, 1020));
        assert!(p.iter().all(|&(x, y)| x < 1920 && y < 1080));
        assert!(luma_points((15, 100)).is_empty());
        assert_eq!(luma_points((16, 9)).len(), 144);
    }

    #[test]
    fn texels_decode_to_a_brightness() {
        use ash::vk::Format as F;
        assert_eq!(texel_luma(F::R8G8B8A8_UNORM, &[255, 255, 255, 255]), Some(1.0));
        assert_eq!(texel_luma(F::R8G8B8A8_UNORM, &[0, 0, 0, 255]), Some(0.0));
        let red = texel_luma(F::R8G8B8A8_UNORM, &[255, 0, 0, 255]).unwrap();
        let blue_as_bgra = texel_luma(F::B8G8R8A8_UNORM, &[0, 0, 255, 255]).unwrap();
        assert!((red - 0.2126).abs() < 1e-6 && (red - blue_as_bgra).abs() < 1e-6);
        // 1.0 in half precision is 0x3c00; 2.0 is 0x4000.
        let one = [0x00, 0x3c, 0x00, 0x3c, 0x00, 0x3c, 0, 0];
        assert!((texel_luma(F::R16G16B16A16_SFLOAT, &one).unwrap() - 1.0).abs() < 1e-6);
        let two = [0x00, 0x40, 0x00, 0x40, 0x00, 0x40, 0, 0];
        assert!((texel_luma(F::R16G16B16A16_SFLOAT, &two).unwrap() - 2.0).abs() < 1e-6);
        assert!((texel_luma(F::A2B10G10R10_UNORM_PACK32, &0x3fff_ffffu32.to_le_bytes()).unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(texel_luma(F::D32_SFLOAT, &[0; 8]), None);
        assert_eq!(texel_luma(F::R8G8B8A8_UNORM, &[1, 2]), None);
        // The mean over two slots of 8 bytes: white and black.
        let mut raw = vec![255u8; 4];
        raw.extend([0; 4]);
        raw.extend([0, 0, 0, 255, 0, 0, 0, 0]);
        assert_eq!(mean_luma(F::R8G8B8A8_UNORM, &raw), Some(0.5));
        assert_eq!(mean_luma(F::D32_SFLOAT, &raw), None);
    }

    #[test]
    fn the_trace_line_has_every_field() {
        let l = PresentTraceLine { n: 1260, planes: vec![0x0100_0005, 0x0100_0009], img: 0xdead_beef, size: (1920, 1080), fmt: 37, result: "shown", luma: Some(0.31254), window: (1258, 1259, 1), path: "composite", rb: None };
        assert_eq!(
            l.format(),
            "tessera-present: n=1260 planes=2 src=0x1000005,0x1000009 img=0xdeadbeef size=1920x1080 fmt=37 result=shown luma=0.3125 shown=1258 copies=1259 dropped=1 path=composite"
        );
        let with_rb = PresentTraceLine { rb: Some([0.5, 1.0, 0.0, 2.0]), ..l.clone() };
        assert!(with_rb.format().ends_with("path=composite rb=0.5,1,0,2"));
        let none = PresentTraceLine { planes: vec![], luma: None, img: 0, result: "skipped", ..l };
        assert!(none.format().contains("planes=0 src= img=0x0 size=1920x1080 fmt=37 result=skipped luma=n/a"));
        assert_eq!(result_kind(&Ok(PresentResult::Dropped)), "dropped");
        assert_eq!(result_kind(&Err("x".into())), "error");
    }
}
