//! The depth twin (`TESSERA_DEPTH_TWIN=1`; off by default): colour images beside a 16-bit depth-with-stencil image
//! that the title also writes through unordered access views.
//!
//! What the title does (sourced):
//! - Its material passes (compute) write a material class into the depth plane of its 16-bit depth-with-stencil image
//!   (console formats 118 to 120) through UAVs, and masks into the stencil plane. The tiled-lighting draws then test
//!   depth EQUAL at z = class times the float nearest 1/65535 (bits `0x37800080`): VIctory-xmem `resource.rs:341-380`,
//!   an earlier private VIctory tree (`host.rs:1402-1428`) (commits `98c654b`, `13bbd6f`), research/52 section 5.
//! - Vulkan gives a depth image no storage use, so `descriptors.rs` refused those views (385 slots in frame 1,
//!   research/10:147) and the writes were dropped.
//!
//! What this module does:
//! - A twinned depth image ([`twinnable`]) gets two storage images of its size, mips and layers: `R16_UNORM` for the
//!   depth plane and `R8_UINT` for the stencil plane, both made with mutable format.
//! - The earlier private VIctory tree gives the title's depth-plane views the format R16_UNORM (`descriptor/host.rs:4229-4236`: the
//!   formats of a depth-stencil format's depth plane go to 56) and its stencil views R8_UINT (`:4204-4227`: 62). That
//!   is the numeric type the title's shaders were compiled for. A view naming another format of the same size passes
//!   through ([`uav_plane`]).
//! - A UAV of the depth image becomes a UAV of the twin of the plane it names (`descriptors.rs`).
//! - Before the depth image is bound as a depth attachment ([`before_depth_use`], called from `lists.rs`
//!   `ensure_rendering`), one pass of ours runs when the twin may be newer:
//!   1. the twins are copied into a buffer;
//!   2. a compute shader turns each 16-bit value u into the float the tiled lighting computes for it ([`depth_of`]);
//!   3. the floats are copied into the depth aspect and the stencil bytes into the stencil aspect.
//!
//! Compute plus copy needs no render pass, no attachment view and no dynamic state, so the only translator state it
//! disturbs is the compute pipeline and the push constants (`lists.rs` `forget_bindings`).
//!
//! // shortcut: what "the twin may be newer" means is an approximation. The descriptor sync that resolves a UAV to the
//! // twin runs after every recording of an `Execute` has been translated (`submit.rs`), so the translator cannot see
//! // which dispatch writes the twin. A pass runs at the first depth bind of an armed twin (one a UAV was resolved to)
//! // in each recording, and again in the same recording when a dispatch or `ExecuteIndirect` was translated since the
//! // last pass. What breaks:
//! // - Depth or stencil that draws or clears wrote into this image, then a later pass, would be overwritten by the
//! //   twin's older values. A note from the earlier private VIctory tree says the title's draws against this image only test (run 29,
//! //   `host.rs:1729-1734`).
//! // - The first submission whose sync arms a twin converts one submission late.
//! // - A UAV that reads the twin after draws or clears wrote the depth image reads stale values: nothing copies depth
//! //   into the twin.
//! // - A shader view of the depth image sees the twin's values only after a depth bind converted them: shader views
//! //   are heap slots and have no bind site in the translator (counted as `srv_of_twinned`).

use crate::device::RenderDevice;
use crate::objects::{ImageObj, Objects};
use ash::vk;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tessera_proto::create::CreateResource;

/// The environment switch.
pub const ENV: &str = "TESSERA_DEPTH_TWIN";

/// The float nearest 1/65535, as bits: the step the title's tiled lighting multiplies a class number by.
pub const DEPTH_STEP_BITS: u32 = 0x3780_0080;

/// The first word of the log line, for `grep`.
pub const PREFIX: &str = "tessera-twin:";

/// True for the switch values that turn the twin on (`1`).
pub(crate) fn parse_switch(v: Option<&str>) -> bool {
    v.is_some_and(|v| v.trim() == "1")
}

/// `TESSERA_DEPTH_TWIN=1` turns the twin on.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_switch(std::env::var(ENV).ok().as_deref()))
}

/// The depth the title computes for the 16-bit value `u`: `float(u) * asfloat(0x37800080)`, one f32 multiply, as the tiled
/// lighting's vertex shaders do (an earlier private VIctory tree, `host.rs:1409-1413`, `resource.rs:4410`). The GPU shader `shaders/depth_twin.comp`
/// computes the same.
pub fn depth_of(u: u16) -> f32 {
    f32::from(u) * f32::from_bits(DEPTH_STEP_BITS)
}

/// True for a resource that gets a twin: a 2D texture of format 118, 119 or 120 with both the depth and the unordered
/// access flag (`flags & 6 == 6`), not multisampled.
pub(crate) fn twinnable(c: &CreateResource) -> bool {
    c.dimension == 3 && (118..=120).contains(&c.format) && c.flags & 6 == 6 && c.sample_count <= 1
}

/// Which twin a UAV writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plane {
    /// The depth plane (16-bit values).
    Depth,
    /// The stencil plane (8-bit values).
    Stencil,
}

/// The plane a UAV of a twinned depth image names, and the format (DXGI numbering) its view of the twin takes.
///
/// - Stencil: the plane word is 1 (word 3 of a 2D view, word 5 of a 2D array view) or the format is a stencil view format
///   (22, 47, the console's 120). The view is R8_UINT (62) unless the title names another 8-bit format (60 to 64).
/// - Depth otherwise. The view is R16_UNORM (56) unless the title names another 16-bit colour format (54, 56 to 59).
///
/// This decoder matches console format 120 directly.
pub fn uav_plane(w: &[u32; 10]) -> (Plane, u32) {
    let plane_word = match w[1] {
        4 => w[3],
        5 => w[5],
        _ => 0,
    };
    if plane_word == 1 || matches!(w[0], 22 | 47 | 120) {
        (Plane::Stencil, if (60..=64).contains(&w[0]) { w[0] } else { 62 })
    } else {
        (Plane::Depth, if matches!(w[0], 54 | 56..=59) { w[0] } else { 56 })
    }
}

/// What the twin rule makes of a UAV of resource `c` with view words `w` (`None`: no twin, the view stays refused). For the
/// dry replay (`dry_desc.rs`), which decides descriptors without a device.
pub fn uav_target(c: &CreateResource, w: &[u32; 10]) -> Option<(Plane, u32)> {
    (enabled() && twinnable(c)).then(|| uav_plane(w))
}

/// The kind name the dry replay gives a UAV that resolves to a twin.
pub fn dry_kind(p: Plane) -> &'static str {
    match p {
        Plane::Depth => "texture UAV (depth twin)",
        Plane::Stencil => "texture UAV (stencil twin)",
    }
}

/// Where the texels of one mip (all its layers) lie in the converter's buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Region {
    /// The mip.
    pub mip: u32,
    /// Width and height of the mip.
    pub width: u32,
    pub height: u32,
    /// The first texel's index; a multiple of 4.
    pub first: u64,
}

/// The texel layout of the converter's buffer: per mip, every layer in order, rows tightly packed, each mip starting on a
/// multiple of 4 texels. Texel `i` is at byte `2 i` of the 16-bit part, `texels * 2 + i` of the stencil part and
/// `texels * 3 + 4 i` of the float part, so every copy offset is a multiple of 4 as depth and stencil copies need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Texels {
    pub regions: Vec<Region>,
    pub layers: u32,
    /// Texels in all, a multiple of 4.
    pub texels: u64,
}

impl Texels {
    pub(crate) fn new(width: u32, height: u32, mips: u32, layers: u32) -> Texels {
        let mut regions = Vec::with_capacity(mips as usize);
        let mut at = 0u64;
        for mip in 0..mips.max(1) {
            let (w, h) = ((width >> mip).max(1), (height >> mip).max(1));
            regions.push(Region { mip, width: w, height: h, first: at });
            at = (at + u64::from(w) * u64::from(h) * u64::from(layers.max(1))).next_multiple_of(4);
        }
        Texels { regions, layers: layers.max(1), texels: at.max(4) }
    }

    /// Bytes of the buffer: two, one and four per texel.
    pub(crate) fn bytes(&self) -> u64 {
        self.texels * 7
    }

    fn stencil_at(&self) -> u64 {
        self.texels * 2
    }

    fn floats_at(&self) -> u64 {
        self.texels * 3
    }
}

/// The 16-bit value of texel `i` in the 16-bit part as the converter reads it: word `i / 2`, low half for even `i`. A CPU twin
/// of `shaders/depth_twin.comp`.
#[cfg(test)]
pub(crate) fn step_at(words: &[u32], i: u64) -> u16 {
    (words[(i >> 1) as usize] >> ((i & 1) << 4)) as u16
}

/// A device-local buffer with a device address, destroyed by [`Twin::destroy`].
pub(crate) struct DeviceBuf {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    address: u64,
}

fn device_buf(dev: &RenderDevice, size: u64) -> Result<DeviceBuf, String> {
    let d = dev.dev();
    let usage = vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
    let bci = vk::BufferCreateInfo::default().size(size.max(16)).usage(usage).sharing_mode(vk::SharingMode::EXCLUSIVE);
    // SAFETY: plain creation on a live device; the objects are destroyed in `Twin::destroy` or here on failure.
    unsafe {
        let buffer = d.create_buffer(&bci, None).map_err(|e| format!("depth twin: vkCreateBuffer: {e}"))?;
        let req = d.get_buffer_memory_requirements(buffer);
        let Some(ty) = dev.gpu.find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::empty()) else {
            d.destroy_buffer(buffer, None);
            return Err("depth twin: no device local memory type for the converter's buffer".into());
        };
        let mut flags = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
        let ai = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty).push_next(&mut flags);
        let memory = match d.allocate_memory(&ai, None) {
            Ok(m) => m,
            Err(e) => {
                d.destroy_buffer(buffer, None);
                return Err(format!("depth twin: vkAllocateMemory: {e}"));
            }
        };
        if let Err(e) = d.bind_buffer_memory(buffer, memory, 0) {
            d.destroy_buffer(buffer, None);
            d.free_memory(memory, None);
            return Err(format!("depth twin: vkBindBufferMemory: {e}"));
        }
        let address = d.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buffer));
        Ok(DeviceBuf { buffer, memory, address })
    }
}

/// The twins of one depth image and what the converter needs for them.
pub struct Twin {
    /// The depth plane's twin, R16_UNORM.
    pub(crate) plane: Rc<ImageObj>,
    /// The stencil plane's twin, R8_UINT.
    pub(crate) stencil: Rc<ImageObj>,
    scratch: DeviceBuf,
    texels: Texels,
    /// A UAV descriptor was resolved to the twin of the depth plane, of the stencil plane. A pass copies only the armed planes, so a
    /// plane the title never writes through a UAV keeps what draws and clears put there.
    armed: [Cell<bool>; 2],
    /// (recording serial, dispatches and `ExecuteIndirect`s translated in it) at the last pass.
    seen: Cell<Option<(u64, u64)>>,
}

impl Twin {
    /// The twins and the converter's buffer, for a depth image of `width` x `height`, `mips` and `layers`. The images are
    /// made by the caller (`objects.rs`, which owns the image heap).
    pub(crate) fn new(dev: &RenderDevice, plane: Rc<ImageObj>, stencil: Rc<ImageObj>, width: u32, height: u32, mips: u32, layers: u32) -> Result<Twin, String> {
        let texels = Texels::new(width, height, mips, layers);
        let scratch = device_buf(dev, texels.bytes())?;
        Ok(Twin { plane, stencil, scratch, texels, armed: [Cell::new(false), Cell::new(false)], seen: Cell::new(None) })
    }

    /// The twin a UAV of `plane` writes.
    pub(crate) fn image(&self, plane: Plane) -> &Rc<ImageObj> {
        match plane {
            Plane::Depth => &self.plane,
            Plane::Stencil => &self.stencil,
        }
    }

    /// A UAV descriptor names a twin now: later depth binds convert.
    pub(crate) fn arm(&self, plane: Plane) {
        self.armed[plane as usize].set(true);
        COUNTS[match plane {
            Plane::Depth => C_UAV_DEPTH,
            Plane::Stencil => C_UAV_STENCIL,
        }]
        .fetch_add(1, Relaxed);
        maybe_log();
    }

    /// Destroys the converter's buffer. The twin images are destroyed by the owner of the image heap.
    pub(crate) fn destroy(&self, dev: &RenderDevice) {
        // SAFETY: made by `device_buf`; the replay waits for every submission that used it before a release is applied.
        unsafe {
            dev.dev().destroy_buffer(self.scratch.buffer, None);
            dev.dev().free_memory(self.scratch.memory, None);
        }
    }
}

/// Whether a pass is due: never before a UAV was resolved to the twin; otherwise at the first depth bind of a recording and
/// after more dispatches in the same recording.
pub(crate) fn due(armed: bool, seen: Option<(u64, u64)>, serial: u64, work: u64) -> bool {
    armed && seen.is_none_or(|(s, w)| s != serial || work > w)
}

/// The converter's compute pipeline (`shaders/depth_twin.comp`), made at the first pass.
pub struct Kit {
    pipeline: vk::Pipeline,
    layout: vk::PipelineLayout,
    device: ash::Device,
}

impl Kit {
    fn new(dev: &RenderDevice) -> Result<Kit, String> {
        let d = dev.dev();
        let range = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).offset(0).size(PUSH_BYTES)];
        let lci = vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&range);
        // SAFETY: plain creation; destroyed in `Drop`.
        let layout = unsafe { d.create_pipeline_layout(&lci, None) }.map_err(|e| format!("depth twin: vkCreatePipelineLayout: {e}"))?;
        let ci = vk::ShaderModuleCreateInfo::default().code(&WORDS);
        // SAFETY: `ci` points at static words; the module is destroyed below.
        let module = match unsafe { d.create_shader_module(&ci, None) } {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: made above, unused.
                unsafe { d.destroy_pipeline_layout(layout, None) };
                return Err(format!("depth twin: vkCreateShaderModule: {e}"));
            }
        };
        let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(c"main");
        let pci = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout);
        // SAFETY: `pci` points at live handles and a static name.
        let r = unsafe { d.create_compute_pipelines(vk::PipelineCache::null(), &[pci], None) };
        // SAFETY: pipeline creation has returned.
        unsafe { d.destroy_shader_module(module, None) };
        match r {
            Ok(p) => Ok(Kit { pipeline: p[0], layout, device: d.clone() }),
            Err((_, e)) => {
                // SAFETY: made above, unused.
                unsafe { d.destroy_pipeline_layout(layout, None) };
                Err(format!("depth twin: vkCreateComputePipelines: {e}"))
            }
        }
    }
}

impl Drop for Kit {
    fn drop(&mut self) {
        // SAFETY: the renderer waits for every submission before it drops the objects (`Objects::destroy_all`).
        unsafe {
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.layout, None);
        }
    }
}

/// Push constants of the converter: the 16-bit part's address, the float part's address, texels, padding.
const PUSH_BYTES: u32 = 24;

fn push_block(src: u64, dst: u64, texels: u32) -> [u8; PUSH_BYTES as usize] {
    let mut b = [0u8; PUSH_BYTES as usize];
    b[0..8].copy_from_slice(&src.to_le_bytes());
    b[8..16].copy_from_slice(&dst.to_le_bytes());
    b[16..20].copy_from_slice(&texels.to_le_bytes());
    b
}

/// Workgroups (x, y) for `texels` invocations of 64: x at most 65,535, the Vulkan minimum of `maxComputeWorkGroupCount`.
pub(crate) fn groups(texels: u64) -> (u32, u32) {
    let n = texels.div_ceil(64).max(1);
    let x = n.min(65_535);
    (x as u32, n.div_ceil(x) as u32)
}

fn full_barrier(d: &ash::Device, cb: vk::CommandBuffer) {
    let mb = [vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
    // SAFETY: recording, outside rendering.
    unsafe { d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb)) };
}

fn copies(t: &Texels, base: u64, bytes: u64, aspect: vk::ImageAspectFlags) -> Vec<vk::BufferImageCopy> {
    t.regions
        .iter()
        .map(|r| {
            vk::BufferImageCopy::default()
                .buffer_offset(base + r.first * bytes)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).mip_level(r.mip).base_array_layer(0).layer_count(t.layers))
                .image_extent(vk::Extent3D { width: r.width, height: r.height, depth: 1 })
        })
        .collect()
}

/// Called by the translator just before `img` is bound as a depth attachment, outside rendering. `work` is the recording's
/// dispatches plus `ExecuteIndirect`s so far. Records the pass into `cb` when [`due`], and returns true when it did: the
/// translator then forgets its compute pipeline and push constants.
pub fn before_depth_use(dev: &RenderDevice, objects: &Objects, cb: vk::CommandBuffer, img: &ImageObj, work: u64) -> bool {
    let Some(t) = img.twin.as_deref() else { return false };
    let [depth, stencil] = [0, 1].map(|i| t.armed[i].get());
    let serial = crate::memprobe::snapshot().recording_cbs;
    if !due(depth || stencil, t.seen.get(), serial, work) {
        COUNTS[if depth || stencil { C_CLEAN } else { C_UNARMED }].fetch_add(1, Relaxed);
        return false;
    }
    let Some(kit) = objects
        .twin_kit
        .get_or_init(|| {
            Kit::new(dev)
                .map_err(|e| {
                    eprintln!("tessera: {e}; depth twins are not converted");
                })
                .ok()
        })
        .as_ref()
    else {
        COUNTS[C_NO_KIT].fetch_add(1, Relaxed);
        return false;
    };
    t.seen.set(Some((serial, work)));
    let d = dev.dev();
    let x = &t.texels;
    let buf = t.scratch.buffer;
    let colour = vk::ImageAspectFlags::COLOR;
    let (gx, gy) = groups(x.texels);
    full_barrier(d, cb);
    // SAFETY: recording outside rendering; every image is live and in the general layout (moved there by the transitions of
    // the submission that made it); the buffer covers `x.bytes()` (`Twin::new`); the kit outlives the submission.
    unsafe {
        if depth {
            d.cmd_copy_image_to_buffer(cb, t.plane.image, vk::ImageLayout::GENERAL, buf, &copies(x, 0, 2, colour));
        }
        if stencil {
            d.cmd_copy_image_to_buffer(cb, t.stencil.image, vk::ImageLayout::GENERAL, buf, &copies(x, x.stencil_at(), 1, colour));
        }
        full_barrier(d, cb);
        if depth {
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, kit.pipeline);
            let texels = u32::try_from(x.texels).unwrap_or(u32::MAX);
            d.cmd_push_constants(cb, kit.layout, vk::ShaderStageFlags::COMPUTE, 0, &push_block(t.scratch.address, t.scratch.address + x.floats_at(), texels));
            d.cmd_dispatch(cb, gx, gy, 1);
            full_barrier(d, cb);
            d.cmd_copy_buffer_to_image(cb, buf, img.image, vk::ImageLayout::GENERAL, &copies(x, x.floats_at(), 4, vk::ImageAspectFlags::DEPTH));
        }
        if stencil {
            d.cmd_copy_buffer_to_image(cb, buf, img.image, vk::ImageLayout::GENERAL, &copies(x, x.stencil_at(), 1, vk::ImageAspectFlags::STENCIL));
        }
    }
    full_barrier(d, cb);
    COUNTS[C_PASSES].fetch_add(1, Relaxed);
    maybe_log();
    true
}

/// A twin was made (or could not be).
pub(crate) fn note_made(ok: bool) {
    COUNTS[if ok { C_MADE } else { C_FAILED }].fetch_add(1, Relaxed);
    maybe_log();
}

/// A shader view of a twinned depth image was written (it reads the depth image, not the twin).
pub(crate) fn note_srv() {
    COUNTS[C_SRV].fetch_add(1, Relaxed);
}

const C_MADE: usize = 0;
const C_FAILED: usize = 1;
const C_UAV_DEPTH: usize = 2;
const C_UAV_STENCIL: usize = 3;
const C_PASSES: usize = 4;
const C_CLEAN: usize = 5;
const C_UNARMED: usize = 6;
const C_NO_KIT: usize = 7;
const C_SRV: usize = 8;
const NAMES: [&str; 9] = ["twins_made", "twins_failed", "uav_to_depth_twin", "uav_to_stencil_twin", "passes", "binds_clean", "binds_unarmed", "binds_no_pipeline", "srv_of_twinned"];

static COUNTS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static TAKEN: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static LAST_LOG_NS: AtomicU64 = AtomicU64::new(0);

/// The counts as one line: totals since the start, and in brackets what changed since the previous line.
pub(crate) fn format_line(now: &[u64; 9], before: &[u64; 9]) -> String {
    let mut s = String::from(PREFIX);
    for (i, n) in NAMES.iter().enumerate() {
        s.push_str(&format!(" {n}={} (+{})", now[i], now[i].saturating_sub(before[i])));
    }
    s
}

/// The line for a period (for the period printer in `live.rs`, beside `drops::take_line`); `None` when the twin is off or
/// nothing changed since the previous line.
pub fn take_line() -> Option<String> {
    if !enabled() {
        return None;
    }
    let now: [u64; 9] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
    let before: [u64; 9] = std::array::from_fn(|i| TAKEN[i].swap(now[i], Relaxed));
    (now != before).then(|| format_line(&now, &before))
}

/// Prints [`take_line`] at most every two seconds of wall time, from the twin's own call sites, so a replay shows the counts
/// without a period printer.
fn maybe_log() {
    let now = crate::stats::wall_ns();
    let last = LAST_LOG_NS.load(Relaxed);
    if now.saturating_sub(last) < 2_000_000_000 || LAST_LOG_NS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    if let Some(l) = take_line() {
        eprintln!("{l}");
    }
}

/// Prints the last counts (at the end of a replay, `Objects::destroy_all`).
pub(crate) fn log_totals() {
    if let Some(l) = take_line() {
        eprintln!("{l}");
    }
}

/// Twins made and conversion passes run since the start (read-only, for the HUD).
pub fn hud_counts() -> (u64, u64) {
    (COUNTS[C_MADE].load(Relaxed), COUNTS[C_PASSES].load(Relaxed))
}

/// SPIR-V of `shaders/depth_twin.comp`, generated; do not edit by hand.
///
/// Regenerate (glslang, Vulkan 1.3 target, then the words as a Rust array):
///
/// ```text
/// glslangValidator -V --target-env vulkan1.3 shaders/depth_twin.comp -o /tmp/depth_twin.spv
/// spirv-val --target-env vulkan1.3 /tmp/depth_twin.spv
/// python3 -I -c "import struct;b=open('/tmp/depth_twin.spv','rb').read();w=struct.unpack('<'+str(len(b)//4)+'I',b);print(', '.join(hex(x) for x in w))"
/// ```
pub(crate) const WORDS: [u32; 515] = [
    0x07230203, 0x00010600, 0x0008000b, 0x0000004d, 0x00000000, 0x00020011, 0x00000001, 0x00020011,
    0x000014e3, 0x0006000b, 0x00000001, 0x4c534c47, 0x6474732e, 0x3035342e, 0x00000000, 0x0003000e,
    0x000014e4, 0x00000001, 0x0009000f, 0x00000005, 0x00000004, 0x6e69616d, 0x00000000, 0x0000000b,
    0x00000010, 0x00000017, 0x00000025, 0x00060010, 0x00000004, 0x00000011, 0x00000040, 0x00000001,
    0x00000001, 0x00030003, 0x00000002, 0x000001cc, 0x00070004, 0x455f4c47, 0x625f5458, 0x65666675,
    0x65725f72, 0x65726566, 0x0065636e, 0x00040005, 0x00000004, 0x6e69616d, 0x00000000, 0x00030005,
    0x00000008, 0x00000069, 0x00060005, 0x0000000b, 0x575f6c67, 0x476b726f, 0x70756f72, 0x00004449,
    0x00070005, 0x00000010, 0x4e5f6c67, 0x6f576d75, 0x72476b72, 0x7370756f, 0x00000000, 0x00080005,
    0x00000017, 0x475f6c67, 0x61626f6c, 0x766e496c, 0x7461636f, 0x496e6f69, 0x00000044, 0x00040005,
    0x0000001e, 0x68737550, 0x00000000, 0x00040006, 0x0000001e, 0x00000000, 0x00637273, 0x00040006,
    0x0000001e, 0x00000001, 0x00747364, 0x00050006, 0x0000001e, 0x00000002, 0x65786574, 0x0000736c,
    0x00040006, 0x0000001e, 0x00000003, 0x00646170, 0x00040005, 0x00000020, 0x70657453, 0x00000073,
    0x00040006, 0x00000020, 0x00000000, 0x00000077, 0x00040005, 0x00000023, 0x74706544, 0x00007368,
    0x00040006, 0x00000023, 0x00000000, 0x00000066, 0x00030005, 0x00000025, 0x00006370, 0x00030005,
    0x00000030, 0x00000075, 0x00040047, 0x0000000b, 0x0000000b, 0x0000001a, 0x00040047, 0x00000010,
    0x0000000b, 0x00000018, 0x00040047, 0x00000017, 0x0000000b, 0x0000001c, 0x00030047, 0x0000001e,
    0x00000002, 0x00050048, 0x0000001e, 0x00000000, 0x00000023, 0x00000000, 0x00050048, 0x0000001e,
    0x00000001, 0x00000023, 0x00000008, 0x00050048, 0x0000001e, 0x00000002, 0x00000023, 0x00000010,
    0x00050048, 0x0000001e, 0x00000003, 0x00000023, 0x00000014, 0x00040047, 0x0000001f, 0x00000006,
    0x00000004, 0x00030047, 0x00000020, 0x00000002, 0x00040048, 0x00000020, 0x00000000, 0x00000018,
    0x00050048, 0x00000020, 0x00000000, 0x00000023, 0x00000000, 0x00040047, 0x00000022, 0x00000006,
    0x00000004, 0x00030047, 0x00000023, 0x00000002, 0x00040048, 0x00000023, 0x00000000, 0x00000019,
    0x00050048, 0x00000023, 0x00000000, 0x00000023, 0x00000000, 0x00020013, 0x00000002, 0x00030021,
    0x00000003, 0x00000002, 0x00040015, 0x00000006, 0x00000020, 0x00000000, 0x00040020, 0x00000007,
    0x00000007, 0x00000006, 0x00040017, 0x00000009, 0x00000006, 0x00000003, 0x00040020, 0x0000000a,
    0x00000001, 0x00000009, 0x0004003b, 0x0000000a, 0x0000000b, 0x00000001, 0x0004002b, 0x00000006,
    0x0000000c, 0x00000001, 0x00040020, 0x0000000d, 0x00000001, 0x00000006, 0x0004003b, 0x0000000a,
    0x00000010, 0x00000001, 0x0004002b, 0x00000006, 0x00000011, 0x00000000, 0x0004002b, 0x00000006,
    0x00000014, 0x00000040, 0x0004003b, 0x0000000a, 0x00000017, 0x00000001, 0x00030027, 0x0000001c,
    0x000014e5, 0x00030027, 0x0000001d, 0x000014e5, 0x0006001e, 0x0000001e, 0x0000001c, 0x0000001d,
    0x00000006, 0x00000006, 0x0003001d, 0x0000001f, 0x00000006, 0x0003001e, 0x00000020, 0x0000001f,
    0x00040020, 0x0000001c, 0x000014e5, 0x00000020, 0x00030016, 0x00000021, 0x00000020, 0x0003001d,
    0x00000022, 0x00000021, 0x0003001e, 0x00000023, 0x00000022, 0x00040020, 0x0000001d, 0x000014e5,
    0x00000023, 0x00040020, 0x00000024, 0x00000009, 0x0000001e, 0x0004003b, 0x00000024, 0x00000025,
    0x00000009, 0x00040015, 0x00000026, 0x00000020, 0x00000001, 0x0004002b, 0x00000026, 0x00000027,
    0x00000002, 0x00040020, 0x00000028, 0x00000009, 0x00000006, 0x00020014, 0x0000002b, 0x0004002b,
    0x00000026, 0x00000031, 0x00000000, 0x00040020, 0x00000032, 0x00000009, 0x0000001c, 0x0004002b,
    0x00000026, 0x00000036, 0x00000001, 0x00040020, 0x00000038, 0x000014e5, 0x00000006, 0x0004002b,
    0x00000026, 0x0000003d, 0x00000004, 0x0004002b, 0x00000006, 0x00000040, 0x0000ffff, 0x00040020,
    0x00000042, 0x00000009, 0x0000001d, 0x0004002b, 0x00000021, 0x00000048, 0x37800080, 0x00040020,
    0x0000004a, 0x000014e5, 0x00000021, 0x0006002c, 0x00000009, 0x0000004c, 0x00000014, 0x0000000c,
    0x0000000c, 0x00050036, 0x00000002, 0x00000004, 0x00000000, 0x00000003, 0x000200f8, 0x00000005,
    0x0004003b, 0x00000007, 0x00000008, 0x00000007, 0x0004003b, 0x00000007, 0x00000030, 0x00000007,
    0x00050041, 0x0000000d, 0x0000000e, 0x0000000b, 0x0000000c, 0x0004003d, 0x00000006, 0x0000000f,
    0x0000000e, 0x00050041, 0x0000000d, 0x00000012, 0x00000010, 0x00000011, 0x0004003d, 0x00000006,
    0x00000013, 0x00000012, 0x00050084, 0x00000006, 0x00000015, 0x00000013, 0x00000014, 0x00050084,
    0x00000006, 0x00000016, 0x0000000f, 0x00000015, 0x00050041, 0x0000000d, 0x00000018, 0x00000017,
    0x00000011, 0x0004003d, 0x00000006, 0x00000019, 0x00000018, 0x00050080, 0x00000006, 0x0000001a,
    0x00000016, 0x00000019, 0x0003003e, 0x00000008, 0x0000001a, 0x0004003d, 0x00000006, 0x0000001b,
    0x00000008, 0x00050041, 0x00000028, 0x00000029, 0x00000025, 0x00000027, 0x0004003d, 0x00000006,
    0x0000002a, 0x00000029, 0x000500ae, 0x0000002b, 0x0000002c, 0x0000001b, 0x0000002a, 0x000300f7,
    0x0000002e, 0x00000000, 0x000400fa, 0x0000002c, 0x0000002d, 0x0000002e, 0x000200f8, 0x0000002d,
    0x000100fd, 0x000200f8, 0x0000002e, 0x00050041, 0x00000032, 0x00000033, 0x00000025, 0x00000031,
    0x0004003d, 0x0000001c, 0x00000034, 0x00000033, 0x0004003d, 0x00000006, 0x00000035, 0x00000008,
    0x000500c2, 0x00000006, 0x00000037, 0x00000035, 0x00000036, 0x00060041, 0x00000038, 0x00000039,
    0x00000034, 0x00000031, 0x00000037, 0x0006003d, 0x00000006, 0x0000003a, 0x00000039, 0x00000002,
    0x00000004, 0x0004003d, 0x00000006, 0x0000003b, 0x00000008, 0x000500c7, 0x00000006, 0x0000003c,
    0x0000003b, 0x0000000c, 0x000500c4, 0x00000006, 0x0000003e, 0x0000003c, 0x0000003d, 0x000500c2,
    0x00000006, 0x0000003f, 0x0000003a, 0x0000003e, 0x000500c7, 0x00000006, 0x00000041, 0x0000003f,
    0x00000040, 0x0003003e, 0x00000030, 0x00000041, 0x00050041, 0x00000042, 0x00000043, 0x00000025,
    0x00000036, 0x0004003d, 0x0000001d, 0x00000044, 0x00000043, 0x0004003d, 0x00000006, 0x00000045,
    0x00000008, 0x0004003d, 0x00000006, 0x00000046, 0x00000030, 0x00040070, 0x00000021, 0x00000047,
    0x00000046, 0x00050085, 0x00000021, 0x00000049, 0x00000047, 0x00000048, 0x00060041, 0x0000004a,
    0x0000004b, 0x00000044, 0x00000031, 0x00000045, 0x0005003e, 0x0000004b, 0x00000049, 0x00000002,
    0x00000004, 0x000100fd, 0x00010038,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_on_only_for_one() {
        assert!(parse_switch(Some("1")));
        for v in [None, Some("0"), Some(""), Some("yes"), Some("2")] {
            assert!(!parse_switch(v), "{v:?}");
        }
    }

    #[test]
    fn depth_of_u_has_the_bits_the_title_computes() {
        // Bits worked out by hand from 0x37800080 = 2^-16 (1 + 2^-16) and checked with Python's f32 rounding
        // (struct.pack('<f', u * c)): u = 1 is the step itself; 258 = 2^8 (1 + 2^-7) gives 2^-8 (1 + 2^-7 + 2^-16 + 2^-23),
        // exact; 4096 gives 2^-4 (1 + 2^-16); 65535 rounds to 1.0.
        let want = [(0u16, 0u32), (1, 0x3780_0080), (258, 0x3b81_0081), (4096, 0x3d80_0080), (65535, 0x3f80_0000)];
        for (u, bits) in want {
            assert_eq!(depth_of(u).to_bits(), bits, "u = {u}");
        }
    }

    #[test]
    fn the_step_differs_from_dividing_by_65535_for_512_values_from_257_on() {
        let differ: Vec<u32> = (0..=u16::MAX).filter(|&u| depth_of(u).to_bits() != (f32::from(u) / 65535.0).to_bits()).map(u32::from).collect();
        assert_eq!(differ.len(), 512);
        assert_eq!(differ.first(), Some(&257));
    }

    #[test]
    fn the_converter_spirv_holds_the_step_and_is_a_module() {
        assert_eq!(WORDS[0], 0x0723_0203);
        assert!(WORDS.contains(&DEPTH_STEP_BITS));
    }

    fn resource(format: u32, flags: u32) -> CreateResource {
        let mut c = crate::objects::Objects::placed_desc(0, &[0; 14]);
        c.dimension = 3;
        c.format = format;
        c.flags = flags;
        c.width = 64;
        c.height = 32;
        c.sample_count = 1;
        c
    }

    #[test]
    fn only_16_bit_depth_stencil_with_depth_and_unordered_flags_is_twinned() {
        for f in 118..=120 {
            assert!(twinnable(&resource(f, 6)), "format {f}");
            assert!(twinnable(&resource(f, 7)), "format {f}");
            assert!(!twinnable(&resource(f, 2)), "format {f} without the unordered flag");
            assert!(!twinnable(&resource(f, 4)), "format {f} without the depth flag");
        }
        for f in [40, 44, 45, 55, 19] {
            assert!(!twinnable(&resource(f, 6)), "format {f}");
        }
        let mut ms = resource(118, 6);
        ms.sample_count = 4;
        assert!(!twinnable(&ms));
        let mut array = resource(118, 6);
        array.dimension = 4;
        assert!(!twinnable(&array));
    }

    #[test]
    fn a_uav_picks_its_plane_and_view_format() {
        let view = |format: u32, dim: u32, plane_at: usize, plane: u32| {
            let mut w = [0u32; 10];
            w[0] = format;
            w[1] = dim;
            w[plane_at] = plane;
            w
        };
        // The depth plane views (119, the whole format 118, none) write R16_UNORM (56).
        assert_eq!(uav_plane(&view(119, 4, 3, 0)), (Plane::Depth, 56));
        assert_eq!(uav_plane(&view(118, 4, 3, 0)), (Plane::Depth, 56));
        assert_eq!(uav_plane(&view(0, 0, 3, 0)), (Plane::Depth, 56));
        // A 16-bit colour format the title names passes through.
        assert_eq!(uav_plane(&view(57, 4, 3, 0)), (Plane::Depth, 57));
        assert_eq!(uav_plane(&view(54, 5, 5, 0)), (Plane::Depth, 54));
        // The stencil plane: by format (120, 22, 47) or by the plane word (word 3 in 2D, word 5 in a 2D array).
        assert_eq!(uav_plane(&view(120, 4, 3, 0)), (Plane::Stencil, 62));
        assert_eq!(uav_plane(&view(47, 4, 3, 0)), (Plane::Stencil, 62));
        assert_eq!(uav_plane(&view(119, 4, 3, 1)), (Plane::Stencil, 62));
        assert_eq!(uav_plane(&view(0, 5, 5, 1)), (Plane::Stencil, 62));
        assert_eq!(uav_plane(&view(61, 4, 3, 1)), (Plane::Stencil, 61));
        // Word 3 of a 2D array view is its first slice, not a plane.
        assert_eq!(uav_plane(&view(119, 5, 3, 1)), (Plane::Depth, 56));
    }

    #[test]
    fn the_buffer_layout_keeps_every_copy_offset_a_multiple_of_four() {
        let t = Texels::new(1919, 1081, 3, 2);
        assert_eq!(t.regions.len(), 3);
        assert_eq!(t.regions[0], Region { mip: 0, width: 1919, height: 1081, first: 0 });
        assert_eq!(t.regions[1].width, 959);
        assert_eq!(t.regions[1].first, (1919u64 * 1081 * 2).next_multiple_of(4));
        assert_eq!(t.regions[2].first, (t.regions[1].first + 959 * 540 * 2).next_multiple_of(4));
        assert_eq!(t.texels % 4, 0);
        for r in &t.regions {
            assert_eq!(r.first % 4, 0);
            // 16-bit, stencil and float parts.
            assert_eq!((2 * r.first) % 4, 0);
            assert_eq!((t.stencil_at() + r.first) % 4, 0);
            assert_eq!((t.floats_at() + 4 * r.first) % 4, 0);
        }
        assert!(t.texels >= t.regions[2].first + 479 * 270 * 2);
        assert_eq!(t.bytes(), t.texels * 7);
    }

    #[test]
    fn the_converter_reads_the_low_half_for_even_texels() {
        let words = [0x0102_0304u32, 0xffff_0000];
        assert_eq!(step_at(&words, 0), 0x0304);
        assert_eq!(step_at(&words, 1), 0x0102);
        assert_eq!(step_at(&words, 2), 0);
        assert_eq!(step_at(&words, 3), 0xffff);
    }

    #[test]
    fn workgroups_cover_every_texel_within_the_x_limit() {
        assert_eq!(groups(1), (1, 1));
        assert_eq!(groups(64), (1, 1));
        assert_eq!(groups(65), (2, 1));
        let (x, y) = groups(4096 * 4096 * 6);
        assert!(x <= 65_535);
        assert!(u64::from(x) * u64::from(y) * 64 >= 4096 * 4096 * 6);
    }

    #[test]
    fn a_pass_is_due_once_per_recording_and_after_more_dispatches() {
        assert!(!due(false, None, 1, 0), "never before a UAV was resolved to the twin");
        assert!(due(true, None, 1, 0));
        assert!(!due(true, Some((1, 0)), 1, 0), "same recording, no dispatch since");
        assert!(due(true, Some((1, 0)), 1, 1), "a dispatch since");
        assert!(due(true, Some((1, 5)), 2, 0), "another recording");
    }

    #[test]
    fn the_line_names_totals_and_changes() {
        let mut now = [0u64; 9];
        now[C_MADE] = 2;
        now[C_PASSES] = 7;
        let mut before = [0u64; 9];
        before[C_PASSES] = 3;
        let l = format_line(&now, &before);
        assert!(l.starts_with("tessera-twin: twins_made=2 (+2) twins_failed=0 (+0)"), "{l}");
        assert!(l.contains(" passes=7 (+4)"), "{l}");
    }

    #[test]
    fn push_block_puts_both_addresses_then_the_count() {
        let b = push_block(0x1122_3344_5566_7788, 0x99, 5);
        assert_eq!(u64::from_le_bytes(b[0..8].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(u64::from_le_bytes(b[8..16].try_into().unwrap()), 0x99);
        assert_eq!(u32::from_le_bytes(b[16..20].try_into().unwrap()), 5);
    }
}
