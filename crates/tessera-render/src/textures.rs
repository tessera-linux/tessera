//! Console texture layouts to images (architecture section 5.4).
//!
//! A texture's texels are in title memory in the console's layout: linear (`layout` 1) or tiled
//! (`layout` = `0x100 | swizzle mode`). The first use of an image through a view converts every mip of
//! every array slice (or depth slice) on the CPU with `victory-formats` ([`victory_formats::texture::Layout::detile`])
//! and uploads the rows in one batched copy per submission. Block-compressed formats are copied block by
//! block as they are. BCPack (the packed block stream the console's hardware unpacks) is not applied: the
//! trace holds title memory, in which the blocks are already unpacked.
//!
//! Not converted, and counted per format with the reason: layout 0 (the console library's own choice),
//! formats `victory-formats` has no layout for, memory without bytes in the trace.
//!
//! // shortcut: in the offline replay an image is converted once. In live mode ([`Uploader::refresh`]) the texels of an image
//! without render, depth or unordered-access use are hashed again (at most `TESSERA_TEX_REFRESH_MB` MiB of title memory per
//! present, round robin; `TESSERA_TEX_REFRESH_PER=submission` makes it per submission, the behaviour before live run 7) and
//! converted again when they changed; `TESSERA_TEX_REFRESH=0` turns that off.
//! What breaks: a texture the GPU writes through a copy keeps what the copy wrote only while its title memory stays as it
//! was; a title that changes more than the budget shows the older picture until the cursor comes round: with `T` bytes watched
//! a texture is looked at every `T / budget` presents (per submission: every `T / (budget x submissions per present)`).
//! Render targets and depth targets are not loaded.
//! // shortcut: a texture whose pages are partly absent from the trace is converted with zeros for the
//! absent pages.
//!
//! # Movie planes (live mode, `TESSERA_MOVIE_PLANES=0` turns it off)
//!
//! The video decoder writes linear R8 plane buffers with the CPU and cycles several of them. A 2D, one-mip, one-sample,
//! linear (swizzle 0), unconverted-so-far R8 texture without render, depth or unordered-access use ([`movie_plane`]) is not
//! converted, hashed or watched. At each submission ([`Uploader::prepare_planes`]) the whole plane is read straight from the
//! title's memory into a mapped staging buffer taken from a small pool ([`PlanePool`]), the buffer-to-image copy is recorded in
//! a command buffer that runs first in that submission's queue submission ([`Uploader::record_planes`]), and the buffer goes back
//! to the pool when the submission's fence has signalled ([`Uploader::release_plane_buffers`]). This is the mechanism of
//! `Staging::movie_plane` / `fill_plane` in `victory-linux-nvidia` (`victory-gpu/src/texture.rs`).
//! // shortcut: every registered plane is copied at the first submission of each present (the native side does not know which
//! planes a submission samples), or at every submission with `TESSERA_MOVIE_PLANES_PER=submission`. What breaks: bytes read
//! and copied for planes no draw samples; a plane written after the present's first submission shows one present late. Once
//! per present is the default because the world has about 37 submissions a present, and every one would read every plane.
//! // shortcut: the planes of one video frame are read one after the other (largest first), not at one instant. If the decoder
//! writes between two reads, the picture combines planes of two decoder frames (the fork does not prevent this either). The
//! reads of one submission follow each other with nothing between them, which keeps the window to the time of those reads.
//! // shortcut: the pool pages that mirror the plane's title memory are not updated (`World::read_title`).

use crate::device::{HostBuf, RenderDevice};
use crate::objects::{ImageObj, record_transitions};
use crate::periodic::M;
use crate::stats::thread_cpu_ns;
use crate::world::World;
use ash::vk;
use std::collections::BTreeMap;
use std::rc::Rc;
use tessera_proto::create::CreateResource;
use victory_formats::texture::{Desc, Dimension, Layout, Swizzle, format};

/// What happened to the textures of one format.
#[derive(Clone, Debug, Default)]
pub struct FormatStat {
    /// Images the uploader was asked about.
    pub asked: u64,
    /// Converted and uploaded.
    pub converted: u64,
    /// Of them with every page present.
    pub complete: u64,
    /// Of them with some pages absent from the trace (zeros there).
    pub partial: u64,
    /// Bytes of console memory read.
    pub bytes_in: u64,
    /// Bytes of linear texel data produced.
    pub bytes_out: u64,
    /// CPU nanoseconds of conversion.
    pub ns: u64,
    /// Not converted, by reason.
    pub skipped: BTreeMap<String, u64>,
}

/// Counters of the texture path, per DXGI format number.
#[derive(Clone, Default)]
pub struct TextureStats {
    /// By format.
    pub by_format: BTreeMap<u32, FormatStat>,
    /// Batches submitted and the wall nanoseconds they took on the GPU queue.
    pub batches: u64,
    /// Wall nanoseconds in the uploads' submissions.
    pub upload_wall_ns: u64,
}

struct Staged {
    data: Vec<u8>,
    image: Rc<ImageObj>,
    regions: Vec<vk::BufferImageCopy>,
}

/// A texture converted in live mode whose memory is watched for changes.
struct Tracked {
    image: Rc<ImageObj>,
    desc: CreateResource,
    len: u64,
    /// Hash of the title memory the image was last converted from.
    hash: u64,
    /// The memory held nothing but zeros then.
    blank: bool,
}

/// Collects converted textures and uploads them in batches.
#[derive(Default)]
pub struct Uploader {
    staged: Vec<Staged>,
    bytes: usize,
    /// Counters.
    pub stats: TextureStats,
    tracked: Vec<Tracked>,
    cursor: usize,
    /// The present generation `looked` counts for, and the bytes of title memory looked at in it (per-present budget).
    budget_gen: u32,
    looked: u64,
    /// Conversions made again because the memory changed, and the lines printed about them.
    pub refreshed: u64,
    logged: u32,
    /// Movie planes, largest first (see the module doc).
    planes: Vec<Plane>,
    /// Staging buffers of the planes: free, or held by a submission that has not finished.
    pool: PlanePool<HostBuf>,
    /// The copies prepared for the submission being built.
    copies: Vec<PlaneCopy>,
    /// The present the last copies were prepared for (`TESSERA_MOVIE_PLANES_PER=present`).
    planes_gen: Option<u32>,
    /// Counters of the movie-plane path.
    pub movie: MovieStats,
}

/// Counters of the movie-plane path, since the start of the run.
#[derive(Clone, Copy, Debug, Default)]
pub struct MovieStats {
    /// Planes registered.
    pub registered: u64,
    /// Plane reads done (one per plane per submission).
    pub reads: u64,
    /// Bytes of title memory read.
    pub bytes: u64,
    /// Wall nanoseconds in the reads.
    pub ns: u64,
    /// Reads of which some 4 KiB piece could not be read (zeros there).
    pub partial: u64,
    /// Reads of which nothing could be read (the plane keeps its last picture).
    pub unreadable: u64,
    /// Reads not made because a staging buffer could not be made.
    pub failed: u64,
    /// Planes left out because their image had not been moved to the general layout yet.
    pub untransitioned: u64,
}

/// Switches of the movie-plane path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MovieConfig {
    /// `TESSERA_MOVIE_PLANES` (default on, `0` off).
    pub on: bool,
    /// Copy the planes at the first submission of a present only (default; `TESSERA_MOVIE_PLANES_PER=submission` copies at each).
    pub per_present: bool,
}

impl MovieConfig {
    /// From the two values of the environment.
    pub fn parse(planes: Option<&str>, per: Option<&str>) -> MovieConfig {
        MovieConfig { on: planes.is_none_or(|v| v != "0"), per_present: per != Some("submission") }
    }

    /// From the environment, read once.
    pub fn get() -> MovieConfig {
        static C: std::sync::OnceLock<MovieConfig> = std::sync::OnceLock::new();
        *C.get_or_init(|| MovieConfig::parse(std::env::var("TESSERA_MOVIE_PLANES").ok().as_deref(), std::env::var("TESSERA_MOVIE_PLANES_PER").ok().as_deref()))
    }
}

/// DXGI_FORMAT_R8_UNORM.
const DXGI_R8_UNORM: u32 = 61;

/// True for the texture a video decoder fills: a 2D, one-mip, one-array-slice, one-sample, linear (swizzle 0, so the `layout`
/// field is 1 or `0x100`) R8_UNORM texture without render, depth or unordered-access use (`flags & 7 == 0`, the rule the refresh
/// list uses). `lay` is the layout [`layout_of`] made for it. Equivalent to `Staging::movie_plane` in `victory-linux-nvidia`
/// (`texture.rs:1241-1253`), whose "one footprint at offset 0" is `mips == 1`, `depth == 1` and `offset == 0` here, and whose
/// "not on demand" has no counterpart (tessera has no sparse levels).
pub(crate) fn movie_plane(dxgi: u32, flags: u32, lay: &Layout) -> bool {
    let d = &lay.desc;
    dxgi == DXGI_R8_UNORM
        && flags & 7 == 0
        && d.dimension == Dimension::Tex2d
        && d.swizzle == Swizzle::LINEAR
        && d.depth == 1
        && d.mips == 1
        && d.samples == 1
        && d.block == 1
        && d.element_bytes == 1
        && lay.mips.len() == 1
        && lay.mips[0].offset == 0
}

/// Whether a texture takes the movie-plane path: the switch is on, the world is live and the shape matches.
pub(crate) fn takes_plane_path(cfg: MovieConfig, live: bool, dxgi: u32, flags: u32, lay: &Layout) -> bool {
    cfg.on && live && movie_plane(dxgi, flags, lay)
}

/// A registered movie plane.
struct Plane {
    image: Rc<ImageObj>,
    /// Title address of the first byte.
    address: u64,
    /// Bytes (and texels: R8) between two rows in title memory.
    pitch: u32,
    width: u32,
    height: u32,
}

impl Plane {
    /// Bytes to read: every row in full but the last, which needs only its texels.
    fn read_bytes(&self) -> u64 {
        u64::from(self.pitch) * u64::from(self.height - 1) + u64::from(self.width)
    }
}

/// A plane copy prepared for the submission being built.
struct PlaneCopy {
    image: Rc<ImageObj>,
    buffer: vk::Buffer,
    pitch: u32,
    width: u32,
    height: u32,
}

/// Staging buffers that go back to the pool only when the submission that uses them has finished. `B` is the buffer.
pub(crate) struct PlanePool<B> {
    /// Free buffers with their capacity in bytes.
    free: Vec<(u64, B)>,
    /// Buffers in use: the submission number, the capacity, the buffer.
    held: Vec<(u32, u64, B)>,
    alive: usize,
    peak: usize,
}

impl<B> Default for PlanePool<B> {
    fn default() -> Self {
        PlanePool { free: Vec::new(), held: Vec::new(), alive: 0, peak: 0 }
    }
}

impl<B> PlanePool<B> {
    /// A buffer of at least `need` bytes for submission `sub`: the smallest free one that fits, else one from `make` (given the
    /// capacity to make, `need` rounded up to 64 KiB). It is held until [`PlanePool::release`] names `sub` or a later one.
    pub(crate) fn take<E>(&mut self, sub: u32, need: u64, make: impl FnOnce(u64) -> Result<B, E>) -> Result<&B, E> {
        let best = self.free.iter().enumerate().filter(|(_, (cap, _))| *cap >= need).min_by_key(|(_, (cap, _))| *cap).map(|(i, _)| i);
        let (cap, b) = match best {
            Some(i) => self.free.swap_remove(i),
            None => {
                let cap = need.next_multiple_of(1 << 16);
                let b = make(cap)?;
                self.alive += 1;
                self.peak = self.peak.max(self.alive);
                (cap, b)
            }
        };
        self.held.push((sub, cap, b));
        Ok(&self.held.last().expect("just pushed").2)
    }

    /// The fence of submission `done` has signalled: buffers held by it and by earlier submissions are free again. At most
    /// `keep` free buffers are kept; the others are dropped (the smallest first).
    pub(crate) fn release(&mut self, done: u32, keep: usize) {
        let mut i = 0;
        while i < self.held.len() {
            if self.held[i].0 <= done {
                let (_, cap, b) = self.held.swap_remove(i);
                self.free.push((cap, b));
            } else {
                i += 1;
            }
        }
        while self.free.len() > keep {
            let small = self.free.iter().enumerate().min_by_key(|(_, (cap, _))| *cap).map(|(i, _)| i).expect("not empty");
            self.free.swap_remove(small);
            self.alive -= 1;
        }
    }

    /// Buffers alive (free and held) and the most there have been at once.
    pub(crate) fn alive_peak(&self) -> (usize, usize) {
        (self.alive, self.peak)
    }

    /// Buffers held by submissions that have not been released.
    pub(crate) fn held(&self) -> usize {
        self.held.len()
    }
}

/// Switches of the live refresh.
#[derive(Clone, Copy, Debug)]
pub struct RefreshConfig {
    /// Watch converted textures (`TESSERA_TEX_REFRESH`, default on).
    pub on: bool,
    /// Bytes of title memory looked at per present, or per submission when `per_present` is false (`TESSERA_TEX_REFRESH_MB`, default 16).
    pub budget: u64,
    /// The budget is per present (`TESSERA_TEX_REFRESH_PER`, default `present`; `submission` restores the older rule).
    pub per_present: bool,
}

impl RefreshConfig {
    /// From the environment, read once.
    pub fn get() -> RefreshConfig {
        static C: std::sync::OnceLock<RefreshConfig> = std::sync::OnceLock::new();
        *C.get_or_init(|| RefreshConfig {
            on: std::env::var("TESSERA_TEX_REFRESH").map_or(true, |v| v != "0"),
            budget: std::env::var("TESSERA_TEX_REFRESH_MB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(16) << 20,
            per_present: std::env::var("TESSERA_TEX_REFRESH_PER").map_or(true, |v| v != "submission"),
        })
    }
}

/// A hash of the title memory `[a, a + len)` (pages without bytes count as zero pages) and whether all of it is zero.
fn memory_hash(world: &World, a: u64, len: u64) -> (u64, bool) {
    let mut h = 0x243f_6a88_85a3_08d3u64;
    let mut zero = true;
    world.for_each_part(a, len, |off, n, bytes| {
        let (x, z) = match bytes {
            Some(b) => crate::world::page_hash(&b[..b.len() / 32 * 32]),
            None => (0, true),
        };
        zero &= z;
        h = (h ^ x ^ off.rotate_left(17) ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
    });
    (h, zero)
}

const FLUSH_BYTES: usize = 192 << 20;

pub(crate) fn swizzle_of(layout: u32) -> Result<Swizzle, String> {
    match layout {
        1 => Ok(Swizzle::LINEAR),
        l if l & 0x100 != 0 => Ok(Swizzle(l & 0xff)),
        _ => Err("layout 0: the console library chose the layout".into()),
    }
}

/// The linear rows of mip 0 of a texture, from its memory (used by the tests). `layout_field` is the
/// resource's `layout` field.
pub fn to_linear(layout_field: u32, dxgi: u32, width: u32, height: u32, layers: u32, mips: u32, memory: &[u8]) -> Result<Vec<u8>, String> {
    let f = format(dxgi).ok_or_else(|| format!("format {dxgi} has no console layout here"))?;
    let swizzle = swizzle_of(layout_field)?;
    let lay = Layout::new(&Desc { dimension: Dimension::Tex2d, width, height, depth: layers.max(1), mips: mips.max(1), element_bytes: f.bytes, block: f.block, samples: 1, swizzle }).map_err(|e| format!("layout: {e:?}"))?;
    if (memory.len() as u64) < lay.size {
        return Err(format!("the memory holds {} bytes and the layout needs {}", memory.len(), lay.size));
    }
    let pitch = (width.div_ceil(f.block) * f.bytes) as usize;
    let rows = height.div_ceil(f.block) as usize;
    let mut out = vec![0u8; pitch * rows];
    lay.detile(memory, 0, 0, &mut out, pitch, 0).map_err(|e| format!("detile: {e:?}"))?;
    Ok(out)
}

impl Uploader {
    /// Converts the texels of `img` (made from `c`) if that has not been done and queues the upload.
    pub fn queue(&mut self, dev: &RenderDevice, world: &World, img: &Rc<ImageObj>, c: &CreateResource) {
        if img.uploaded.replace(true) {
            return;
        }
        let st = self.stats.by_format.entry(c.format).or_default();
        st.asked += 1;
        if img.is_depth || c.flags & 3 != 0 {
            *st.skipped.entry("render or depth target: drawn, not loaded".into()).or_default() += 1;
            return;
        }
        // A video plane is copied from title memory at each submission, not converted here (see the module doc).
        if let Ok((_, lay)) = layout_of(img, c)
            && takes_plane_path(MovieConfig::get(), world.is_live(), c.format, c.flags, &lay)
        {
            self.register_plane(img, c, &lay);
            *self.stats.by_format.entry(c.format).or_default().skipped.entry("movie plane: copied from title memory at each submission".into()).or_default() += 1;
            return;
        }
        // A placed texture has no `CreateResource` record: declare its memory before `convert` reads it (a no-op when already declared).
        if let Ok((_, lay)) = layout_of(img, c) {
            world.add_cpu_read_range(c.address, lay.size);
        }
        let t0 = thread_cpu_ns();
        let wall0 = crate::stats::wall_ns();
        let _site = crate::sites::enter(crate::sites::Site::TexConvert);
        let r = convert(world, img, c);
        if crate::drawlog::enabled() {
            let zero = layout_of(img, c).ok().map(|(_, lay)| memory_hash(world, c.address, lay.size).1);
            let what = match &r {
                Ok(v) => format!("converted {} bytes{}", v.data.len(), if v.partial { " (some pages without bytes)" } else { "" }),
                Err(why) => format!("NOT converted: {why}"),
            };
            crate::drawlog::line(&format!(
                "tessera-tex: queue address {:#x} format {} {}x{} mips {} layout {:#x} flags {:#x} dimension {}: {what}; memory all zero: {}",
                c.address,
                c.format,
                c.width,
                c.height,
                img.mips,
                c.layout,
                c.flags,
                c.dimension,
                zero.map_or("unknown".to_string(), |z| z.to_string())
            ));
        }
        let ns = thread_cpu_ns() - t0;
        crate::periodic::add(crate::periodic::M::TexConvNs, crate::stats::wall_ns() - wall0);
        if let Ok(conv) = &r {
            crate::periodic::add(crate::periodic::M::TexConvN, 1);
            crate::periodic::add(crate::periodic::M::TexConvBytes, conv.data.len() as u64);
        }
        let st = self.stats.by_format.entry(c.format).or_default();
        st.ns += ns;
        match r {
            Ok(conv) => {
                st.converted += 1;
                if conv.partial {
                    st.partial += 1;
                } else {
                    st.complete += 1;
                }
                st.bytes_in += conv.bytes_in;
                st.bytes_out += conv.data.len() as u64;
                self.bytes += conv.data.len();
                if world.is_live() && c.flags & 7 == 0 && RefreshConfig::get().on {
                    let (hash, blank) = memory_hash(world, c.address, conv.bytes_in);
                    self.tracked.push(Tracked { image: img.clone(), desc: *c, len: conv.bytes_in, hash, blank });
                }
                self.staged.push(Staged { data: conv.data, image: img.clone(), regions: conv.regions });
                if self.full() {
                    // Stage no more than a batch's worth of converted bytes in memory.
                    if let Err(e) = self.flush(dev, &[]) {
                        self.stats.by_format.entry(c.format).or_default().skipped.insert(format!("upload failed: {e}"), 1);
                    }
                }
            }
            Err(why) => {
                // A texture whose memory holds no page yet is converted again when the title writes it (live mode).
                if world.is_live() && why.starts_with("no page of the texture's memory") && c.flags & 7 == 0 && RefreshConfig::get().on
                    && let Ok((_, lay)) = layout_of(img, c)
                {
                    let (hash, _) = memory_hash(world, c.address, lay.size);
                    self.tracked.push(Tracked { image: img.clone(), desc: *c, len: lay.size, hash, blank: true });
                }
                *st.skipped.entry(why).or_default() += 1
            }
        }
    }

    /// Live mode: converts again the watched textures whose title memory changed since their last conversion. Looks at no
    /// more than the configured bytes per call, from where the last call stopped. Returns how many it converted.
    pub fn refresh(&mut self, world: &World) -> usize {
        let cfg = RefreshConfig::get();
        if !cfg.on || !world.is_live() || self.tracked.is_empty() {
            return 0;
        }
        let n = self.tracked.len();
        let _site = crate::sites::enter(crate::sites::Site::TexRefresh);
        let present = world.present_gen();
        if !cfg.per_present || self.budget_gen != present {
            self.budget_gen = present;
            self.looked = 0;
        }
        let mut done = 0usize;
        let mut k = 0usize;
        while k < n && self.looked < cfg.budget {
            let i = (self.cursor + k) % n;
            k += 1;
            let (addr, len) = (self.tracked[i].desc.address, self.tracked[i].len);
            self.looked += len;
            let (h, zero) = memory_hash(world, addr, len);
            if h == self.tracked[i].hash {
                continue;
            }
            let (was_blank, desc, image) = (self.tracked[i].blank, self.tracked[i].desc, self.tracked[i].image.clone());
            self.tracked[i].hash = h;
            self.tracked[i].blank = zero;
            let t0 = crate::stats::wall_ns();
            let r = convert(world, &image, &desc);
            crate::periodic::add(crate::periodic::M::TexConvNs, crate::stats::wall_ns() - t0);
            match r {
                Ok(conv) => {
                    crate::periodic::add(crate::periodic::M::TexConvN, 1);
                    crate::periodic::add(crate::periodic::M::TexConvBytes, conv.data.len() as u64);
                    self.bytes += conv.data.len();
                    self.staged.push(Staged { data: conv.data, image, regions: conv.regions });
                    self.refreshed += 1;
                    done += 1;
                    if self.logged < 24 {
                        self.logged += 1;
                        eprintln!(
                            "tessera-live: texture refreshed (memory changed since its conversion): address {:#x} format {} {}x{} layout {:#x} {} bytes{}",
                            desc.address,
                            desc.format,
                            desc.width,
                            desc.height,
                            desc.layout,
                            len,
                            if was_blank { ", it was all zeros when first converted" } else { "" }
                        );
                    }
                }
                Err(why) => {
                    if self.logged < 24 {
                        self.logged += 1;
                        eprintln!("tessera-live: texture at {:#x} changed and could not be converted again: {why}", desc.address);
                    }
                }
            }
        }
        self.cursor = (self.cursor + k) % n;
        done
    }

    /// Drops every reference to `img` (tracked for refresh, or staged for upload). Called before the host image is destroyed:
    /// a refresh or a staged upload of a destroyed `VkImage` crashes the driver (live run 6).
    pub fn forget(&mut self, img: &Rc<ImageObj>) {
        self.tracked.retain(|t| !Rc::ptr_eq(&t.image, img));
        self.staged.retain(|s| !Rc::ptr_eq(&s.image, img));
        self.planes.retain(|p| !Rc::ptr_eq(&p.image, img));
        self.copies.retain(|c| !Rc::ptr_eq(&c.image, img));
        if self.cursor >= self.tracked.len() {
            self.cursor = 0;
        }
    }

    /// Adds a movie plane (largest first, so that the pool's best fit gives each plane a buffer of its own size).
    fn register_plane(&mut self, img: &Rc<ImageObj>, c: &CreateResource, lay: &Layout) {
        let plane = Plane { image: img.clone(), address: c.address, pitch: lay.mips[0].pitch * lay.desc.element_bytes, width: img.width, height: img.height };
        let at = self.planes.partition_point(|p| p.read_bytes() >= plane.read_bytes());
        self.planes.insert(at, plane);
        self.movie.registered += 1;
    }

    /// Reads every movie plane from title memory into a pooled staging buffer for submission `sub` (`done` is the last
    /// submission known finished). `run` false only drops the copies of an earlier submission (the submission skips the GPU).
    /// Never fails: a plane that cannot be prepared keeps its last picture and is counted.
    pub fn prepare_planes(&mut self, dev: &RenderDevice, world: &World, sub: u32, done: u32, run: bool) {
        self.copies.clear();
        self.pool.release(done, self.planes.len());
        if !run || self.planes.is_empty() || !world.is_live() {
            return;
        }
        if MovieConfig::get().per_present {
            let present = world.present_gen();
            if self.planes_gen == Some(present) {
                return;
            }
            self.planes_gen = Some(present);
        }
        let _timed = crate::periodic::Timed::new(M::PlaneNs);
        let t0 = crate::stats::wall_ns();
        for p in &self.planes {
            // New images are moved to the general layout by the flush that ran before this; one that was not is left for the next submission.
            if !p.image.transitioned.get() {
                self.movie.untransitioned += 1;
                continue;
            }
            let need = p.read_bytes();
            let buf = match self.pool.take(sub, need, |cap| dev.host_buffer(cap, vk::BufferUsageFlags::TRANSFER_SRC)) {
                Ok(b) => b,
                Err(e) => {
                    self.movie.failed += 1;
                    if self.movie.failed <= 3 {
                        eprintln!("tessera-live: no staging buffer of {need} bytes for a movie plane at {:#x}: {e}", p.address);
                    }
                    continue;
                }
            };
            // SAFETY of the unchecked access: the buffer is held for this submission only, nothing else reads or writes it, and the GPU does not use it until the submit.
            let out = &mut buf.bytes_mut_unchecked()[..need as usize];
            let got = world.read_title(p.address, out);
            crate::tee::title_bytes(world, p.address, need);
            self.movie.reads += 1;
            self.movie.bytes += need;
            crate::periodic::add(M::PlaneN, 1);
            crate::periodic::add(M::PlaneBytes, need);
            if got == 0 {
                // Nothing of the plane is readable: the image keeps what it holds (the old path does the same when no page has bytes).
                self.movie.unreadable += 1;
                continue;
            }
            self.movie.partial += u64::from((got as u64) < need);
            self.copies.push(PlaneCopy { image: p.image.clone(), buffer: buf.buffer, pitch: p.pitch, width: p.width, height: p.height });
        }
        self.movie.ns += crate::stats::wall_ns() - t0;
    }

    /// True when [`Uploader::prepare_planes`] left copies to record.
    pub fn has_plane_copies(&self) -> bool {
        !self.copies.is_empty()
    }

    /// Records the prepared copies into `cb`: the buffer rows go to the images in the general layout, then a barrier makes the
    /// writes visible to everything later in the queue submission.
    pub fn record_planes(&self, d: &ash::Device, cb: vk::CommandBuffer) {
        let mb = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
        // SAFETY: recording; each image is live (`forget` drops a released image's copy and a release waits for the submissions
        // handed out) and in the general layout, the staging buffers are held by the pool until this submission's fence signals.
        unsafe {
            d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb));
            for c in &self.copies {
                let region = vk::BufferImageCopy::default()
                    .buffer_offset(0)
                    .buffer_row_length(c.pitch)
                    .buffer_image_height(c.height)
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(0).base_array_layer(0).layer_count(1))
                    .image_extent(vk::Extent3D { width: c.width, height: c.height, depth: 1 });
                d.cmd_copy_buffer_to_image(cb, c.buffer, c.image.image, vk::ImageLayout::GENERAL, &[region]);
            }
            d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb));
        }
    }

    /// The fence of submission `done` has signalled: its staging buffers go back to the pool.
    pub fn release_plane_buffers(&mut self, done: u32) {
        self.pool.release(done, self.planes.len());
    }

    /// The `tessera-planes:` line printed beside the cost line: whether the path is on, how many planes and buffers, totals since the start.
    pub fn plane_line(&self, at_present: u64) -> String {
        let cfg = MovieConfig::get();
        let (alive, peak) = self.pool.alive_peak();
        let m = &self.movie;
        format!(
            "tessera-planes: at_present={at_present} on={} per={} planes={} registered={} pool_alive={alive} pool_peak={peak} pool_held={} reads={} read_mib={} read_ms={:.1} partial={} unreadable={} failed={} untransitioned={}",
            u8::from(cfg.on),
            if cfg.per_present { "present" } else { "submission" },
            self.planes.len(),
            m.registered,
            self.pool.held(),
            m.reads,
            m.bytes >> 20,
            m.ns as f64 / 1e6,
            m.partial,
            m.unreadable,
            m.failed,
            m.untransitioned
        )
    }

    /// Live diagnostics: how many textures are watched and how many of them were all zeros when converted.
    pub fn watched(&self) -> (usize, usize) {
        (self.tracked.len(), self.tracked.iter().filter(|t| t.blank).count())
    }

    /// True when enough is staged that it should go to the GPU before more is converted.
    pub fn full(&self) -> bool {
        self.bytes >= FLUSH_BYTES
    }

    /// Uploads everything staged, plus the layout change of every pending image, and waits.
    pub fn flush(&mut self, dev: &RenderDevice, pending: &[Rc<ImageObj>]) -> Result<(), String> {
        if self.staged.is_empty() && pending.is_empty() {
            return Ok(());
        }
        if !self.staged.is_empty() { crate::submit::settle_before_hazard(crate::periodic::SettleSite::TextureUpload).map_err(|e| e.to_string())?; }
        let _timed = crate::periodic::Timed::new(crate::periodic::M::TexUpNs);
        crate::periodic::add(crate::periodic::M::TexUpN, 1);
        crate::periodic::add(crate::periodic::M::TexUpBytes, self.staged.iter().map(|s| s.data.len() as u64).sum());
        let total: usize = self.staged.iter().map(|s| s.data.len().next_multiple_of(16)).sum();
        let buf: Option<HostBuf> = if total > 0 { Some(dev.host_buffer(total as u64, vk::BufferUsageFlags::TRANSFER_SRC).map_err(|e| e.to_string())?) } else { None };
        let mut offsets = Vec::with_capacity(self.staged.len());
        if let Some(b) = &buf {
            let dst = b.bytes_mut_unchecked();
            let mut at = 0usize;
            for s in &self.staged {
                dst[at..at + s.data.len()].copy_from_slice(&s.data);
                offsets.push(at as u64);
                at += s.data.len().next_multiple_of(16);
            }
        }
        let t = std::time::Instant::now();
        let staged = std::mem::take(&mut self.staged);
        let mut all: Vec<Rc<ImageObj>> = pending.to_vec();
        all.extend(staged.iter().map(|s| s.image.clone()));
        dev.gpu
            .one_shot(|d, cb| {
                record_transitions(dev, &all, cb);
                let mb = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
                // SAFETY: recording; the images are in the general layout (the barriers above) and the
                // staging buffer is live until the wait below returns.
                unsafe {
                    d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb));
                    for (s, off) in staged.iter().zip(&offsets) {
                        let regions: Vec<vk::BufferImageCopy> = s.regions.iter().map(|r| r.buffer_offset(r.buffer_offset + off)).collect();
                        if let Some(b) = &buf {
                            d.cmd_copy_buffer_to_image(cb, b.buffer, s.image.image, vk::ImageLayout::GENERAL, &regions);
                        }
                    }
                    d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb));
                }
            })
            .map_err(|e| format!("upload: {e}"))?;
        self.stats.batches += 1;
        self.stats.upload_wall_ns += t.elapsed().as_nanos() as u64;
        self.bytes = 0;
        Ok(())
    }
}

struct Converted {
    data: Vec<u8>,
    regions: Vec<vk::BufferImageCopy>,
    bytes_in: u64,
    partial: bool,
}

fn layout_of(img: &ImageObj, c: &CreateResource) -> Result<(victory_formats::texture::Format, Layout), String> {
    let f = format(c.format).ok_or_else(|| format!("format {} has no console layout here", c.format))?;
    let swizzle = swizzle_of(c.layout)?;
    if c.sample_count > 1 {
        return Err("multisampled".into());
    }
    let (dimension, third) = match c.dimension {
        2 => (Dimension::Tex1d, img.layers),
        4 => (Dimension::Tex3d, img.depth),
        _ => (Dimension::Tex2d, img.layers),
    };
    let lay = Layout::new(&Desc { dimension, width: img.width, height: img.height, depth: third, mips: img.mips, element_bytes: f.bytes, block: f.block, samples: 1, swizzle }).map_err(|e| format!("layout {e:?}"))?;
    if !lay.addressable() {
        return Err("the swizzle mode has no addressing here".into());
    }
    Ok((f, lay))
}

fn convert(world: &World, img: &ImageObj, c: &CreateResource) -> Result<Converted, String> {
    let (f, lay) = layout_of(img, c)?;
    let (mem, partial) = match world.read(c.address, lay.size as usize) {
        Some(mem) => (mem, false),
        None => {
            let (v, p, t) = world.read_lenient(c.address, lay.size as usize);
            if p == 0 {
                return Err(format!("no page of the texture's memory has bytes in the trace ({t} pages)"));
            }
            (std::borrow::Cow::Owned(v), true)
        }
    };
    let mut data: Vec<u8> = Vec::new();
    let mut regions = Vec::new();
    let layers = if img.is_3d { 1 } else { img.layers };
    for layer in 0..layers {
        for mip in 0..img.mips {
            let w_t = (img.width >> mip).max(1);
            let h_t = (img.height >> mip).max(1);
            let d_t = if img.is_3d { (img.depth >> mip).max(1) } else { 1 };
            let w_el = w_t.div_ceil(f.block);
            let h_el = h_t.div_ceil(f.block);
            let pitch = (w_el * f.bytes) as usize;
            let depth_pitch = pitch * h_el as usize;
            let size = depth_pitch * d_t as usize;
            let off = data.len().next_multiple_of(16);
            data.resize(off + size, 0);
            lay.detile(&mem, mip, layer, &mut data[off..off + size], pitch, depth_pitch).map_err(|e| format!("detile {e:?}"))?;
            regions.push(
                vk::BufferImageCopy::default()
                    .buffer_offset(off as u64)
                    .buffer_row_length(w_el * f.block)
                    .buffer_image_height(h_el * f.block)
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(mip).base_array_layer(layer).layer_count(1))
                    .image_extent(vk::Extent3D { width: w_t, height: h_t, depth: d_t }),
            );
        }
    }
    Ok(Converted { data, regions, bytes_in: lay.size, partial })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_released_image_is_neither_refreshed_nor_uploaded() {
        let (a, b) = (Rc::new(ImageObj::bare()), Rc::new(ImageObj::bare()));
        let mut up = Uploader::default();
        for i in [&a, &b] {
            up.tracked.push(Tracked { image: i.clone(), desc: crate::objects::resource_from_words(0, &[0; 14]), len: 0, hash: 0, blank: false });
            up.staged.push(Staged { data: vec![0; 4], image: i.clone(), regions: Vec::new() });
        }
        up.cursor = 1;
        up.forget(&a);
        assert_eq!(up.watched().0, 1);
        assert!(up.tracked.iter().all(|t| !Rc::ptr_eq(&t.image, &a)) && up.staged.iter().all(|s| !Rc::ptr_eq(&s.image, &a)));
        assert!(up.staged.len() == 1 && Rc::ptr_eq(&up.staged[0].image, &b));
        up.forget(&b);
        assert_eq!((up.tracked.len(), up.staged.len(), up.cursor), (0, 0, 0));
    }

    fn plane_layout(dimension: Dimension, w: u32, h: u32, depth: u32, mips: u32, bytes: u32, swizzle: Swizzle) -> Layout {
        Layout::new(&Desc { dimension, width: w, height: h, depth, mips, element_bytes: bytes, block: 1, samples: 1, swizzle }).unwrap()
    }

    #[test]
    fn the_movie_plane_shape_is_accepted_and_the_others_are_not() {
        let plane = plane_layout(Dimension::Tex2d, 1920, 1080, 1, 1, 1, Swizzle::LINEAR);
        assert!(movie_plane(61, 0, &plane));
        // The layout field the title's video textures carry (measured in live runs 10 to 13: `layout 0x100`) means swizzle 0.
        assert_eq!(swizzle_of(0x100).unwrap(), Swizzle::LINEAR);
        assert_eq!(swizzle_of(1).unwrap(), Swizzle::LINEAR);
        assert!(swizzle_of(0).is_err(), "layout 0 has no layout here, so it never reaches the predicate");
        // Rows are 256-byte aligned: 1920 texels sit in 2048-byte rows, 3840 in 3840-byte rows (the sizes of the logged textures).
        assert_eq!(plane.mips[0].pitch * plane.desc.element_bytes, 2048);
        assert_eq!(plane.size, 2_211_840);
        assert_eq!(plane_layout(Dimension::Tex2d, 3840, 2160, 1, 1, 1, Swizzle::LINEAR).size, 8_294_400);
        // Rejected.
        assert!(!movie_plane(61, 0, &plane_layout(Dimension::Tex2d, 1920, 1080, 1, 2, 1, Swizzle::LINEAR)), "two mips");
        assert!(!movie_plane(61, 0, &plane_layout(Dimension::Tex2d, 1920, 1080, 1, 1, 1, Swizzle::SW_64KB_S)), "tiled");
        assert!(!movie_plane(62, 0, &plane), "R8_UINT");
        assert!(!movie_plane(28, 0, &plane_layout(Dimension::Tex2d, 1920, 1080, 1, 1, 4, Swizzle::LINEAR)), "RGBA8");
        assert!(!movie_plane(61, 0, &plane_layout(Dimension::Tex3d, 64, 64, 4, 1, 1, Swizzle::LINEAR)), "3D");
        assert!(!movie_plane(61, 0, &plane_layout(Dimension::Tex3d, 64, 64, 1, 1, 1, Swizzle::LINEAR)), "3D of depth 1");
        assert!(!movie_plane(61, 0, &plane_layout(Dimension::Tex2d, 64, 64, 4, 1, 1, Swizzle::LINEAR)), "an array");
        assert!(!movie_plane(61, 0, &plane_layout(Dimension::Tex1d, 64, 1, 1, 1, 1, Swizzle::LINEAR)), "1D");
        assert!(!movie_plane(61, 1, &plane) && !movie_plane(61, 2, &plane) && !movie_plane(61, 4, &plane), "render, depth or unordered use");
        assert!(movie_plane(61, 0x30_0000, &plane), "the other flag bits of the logged video textures (0x300000) do not matter");
    }

    #[test]
    fn the_switch_selects_the_old_path() {
        let plane = plane_layout(Dimension::Tex2d, 1920, 1080, 1, 1, 1, Swizzle::LINEAR);
        let on = MovieConfig::parse(None, None);
        let off = MovieConfig::parse(Some("0"), None);
        assert!(on.on && on.per_present && !off.on, "once per present is the default");
        assert!(MovieConfig::parse(Some("1"), Some("present")).per_present && MovieConfig::parse(Some("1"), Some("present")).on);
        assert!(!MovieConfig::parse(None, Some("submission")).per_present);
        assert!(takes_plane_path(on, true, 61, 0, &plane));
        assert!(!takes_plane_path(off, true, 61, 0, &plane), "TESSERA_MOVIE_PLANES=0: the plane is converted and watched as before");
        assert!(!takes_plane_path(on, false, 61, 0, &plane), "the offline replay has no title memory to read from");
        assert!(!takes_plane_path(on, true, 61, 1, &plane));
    }

    #[test]
    fn the_pool_gives_a_buffer_back_only_after_its_fence() {
        let made = std::cell::Cell::new(0u32);
        let mut pool: PlanePool<u32> = PlanePool::default();
        let make = |_cap: u64| -> Result<u32, ()> {
            made.set(made.get() + 1);
            Ok(made.get())
        };
        // Submission 1 takes two buffers: they are two different ones.
        let a = *pool.take(1, 1000, make).unwrap();
        let b = *pool.take(1, 100_000, make).unwrap();
        assert_ne!(a, b);
        assert_eq!((pool.held(), pool.alive_peak()), (2, (2, 2)));
        // Submission 2 is built before 1 has finished: nothing of 1 may be handed out.
        let c = *pool.take(2, 1000, make).unwrap();
        assert!(c != a && c != b);
        assert_eq!(pool.alive_peak(), (3, 3));
        // The fence of 0 or of nothing frees nothing.
        pool.release(0, 8);
        assert_eq!(pool.held(), 3);
        // The fence of 1 frees the two buffers of 1 and not the one of 2.
        pool.release(1, 8);
        assert_eq!(pool.held(), 1);
        // The next submission reuses them (the smallest that fits first) and makes none.
        let d = *pool.take(3, 1500, make).unwrap();
        assert_eq!(d, a, "of the free buffers (64 KiB and 128 KiB) the smaller one that fits is taken");
        assert_eq!(made.get(), 3);
        // A bigger request than any free buffer makes a new one; the peak follows.
        let e = *pool.take(3, 1 << 20, make).unwrap();
        assert_eq!((made.get(), e), (4, 4));
        assert_eq!(pool.alive_peak(), (4, 4));
        // Everything finished: the free list is cut to `keep` and `alive` follows, the peak stays.
        pool.release(3, 1);
        assert_eq!((pool.held(), pool.alive_peak()), (0, (1, 4)));
        // A failing `make` is reported and leaves the pool as it was.
        let fail = |_cap: u64| -> Result<u32, &'static str> { Err("no memory") };
        assert_eq!(pool.take(4, 1 << 24, fail).err(), Some("no memory"));
        assert_eq!((pool.held(), pool.alive_peak()), (0, (1, 4)));
    }

    #[test]
    fn planes_are_kept_largest_first_and_a_released_image_loses_its_plane_and_its_copy() {
        let lay = plane_layout(Dimension::Tex2d, 1920, 1080, 1, 1, 1, Swizzle::LINEAR);
        let image = |w: u32, h: u32| {
            let mut i = ImageObj::bare();
            i.width = w;
            i.height = h;
            Rc::new(i)
        };
        let (small, big, small2) = (image(1920, 1080), image(3840, 2160), image(1920, 1080));
        let mut up = Uploader::default();
        let c = crate::objects::resource_from_words(0xc4c0_0000, &[0; 14]);
        up.register_plane(&small, &c, &lay);
        up.register_plane(&big, &c, &plane_layout(Dimension::Tex2d, 3840, 2160, 1, 1, 1, Swizzle::LINEAR));
        up.register_plane(&small2, &c, &lay);
        assert!(Rc::ptr_eq(&up.planes[0].image, &big));
        assert_eq!(up.planes[0].read_bytes(), 3840 * 2159 + 3840);
        assert_eq!(up.planes[1].read_bytes(), 2048 * 1079 + 1920);
        assert_eq!(up.movie.registered, 3);
        up.copies.push(PlaneCopy { image: small.clone(), buffer: vk::Buffer::null(), pitch: 2048, width: 1920, height: 1080 });
        up.copies.push(PlaneCopy { image: big.clone(), buffer: vk::Buffer::null(), pitch: 3840, width: 3840, height: 2160 });
        assert!(up.has_plane_copies());
        up.forget(&small);
        assert_eq!(up.planes.len(), 2);
        assert!(up.planes.iter().all(|p| !Rc::ptr_eq(&p.image, &small)));
        assert!(up.copies.len() == 1 && Rc::ptr_eq(&up.copies[0].image, &big));
        // A plane is not tracked, staged or converted by the old path.
        assert_eq!((up.tracked.len(), up.staged.len()), (0, 0));
    }

    #[test]
    fn tiled_memory_converts_back_to_the_rows_it_was_made_from() {
        let (w, h) = (37u32, 21u32);
        let rows: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 + i / 5) as u8).collect();
        let mut tested = 0;
        for sw in [Swizzle::SW_256B_S, Swizzle::SW_4KB_S, Swizzle::SW_64KB_S, Swizzle::SW_64KB_D, Swizzle::SW_64KB_S_X, Swizzle::SW_64KB_Z_X] {
            let lay = Layout::new(&Desc { dimension: Dimension::Tex2d, width: w, height: h, depth: 1, mips: 1, element_bytes: 4, block: 1, samples: 1, swizzle: sw }).unwrap();
            if !lay.addressable() {
                continue;
            }
            tested += 1;
            let mut tiled = vec![0u8; lay.size as usize];
            lay.tile(&mut tiled, 0, 0, &rows, (w * 4) as usize, 0).unwrap();
            assert_ne!(tiled[..rows.len().min(tiled.len())], rows[..rows.len().min(tiled.len())], "{sw:?} should not be the linear order");
            let back = to_linear(0x100 | sw.0, 28, w, h, 1, 1, &tiled).unwrap();
            assert_eq!(back, rows, "{sw:?}");
        }
        assert!(tested >= 2, "only {tested} swizzle modes could be tested");
        assert!(to_linear(0, 28, w, h, 1, 1, &[]).unwrap_err().contains("layout 0"));
        assert!(to_linear(0x109, 28, w, h, 1, 1, &[0; 16]).is_err());
    }
}
