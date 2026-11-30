//! The object table, built from the trace's creation records (architecture section 6.1).
//!
//! - Buffers hold no Vulkan object: they are a title address and a size, and the GPU reaches them
//!   through the pool's sparse mirror ([`crate::world::World::gpu_view`]).
//! - Textures and render targets are `VkImage`s made on first use, not when the trace creates them: a real
//!   trace creates tens of thousands of textures (22 GiB of title memory in the first capture) and a frame
//!   uses a few thousand. Images are sub-allocated from large device-local blocks.
//!   // shortcut: an image does not alias title memory. A title that writes a texture's memory by the CPU
//!   // reaches the image only through the texture upload path (`textures.rs`); a title that reads a render
//!   // target's memory with the CPU or draws into memory that a buffer view also names sees nothing of it.
//! - Every image lives in `GENERAL` layout for its whole life. `ResourceBarrier` becomes a memory
//!   barrier, not a layout change (see `lists.rs`).
//! - Descriptor heaps, query heaps, signatures and pipelines are kept as their creation records.

use crate::device::RenderDevice;
use crate::image_heap::{ImageHeap, Place};
use ash::vk;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use tessera_proto::ObjectId;
use tessera_proto::create::{CreateCommandSignature, CreateDescriptorHeap, CreateResource};
use tessera_proto::views::DefineShape;

/// `TESSERA_NO_FMT67=1`: format 67 has no Vulkan equivalent (the behaviour before `docs/research/26`).
fn fmt67_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("TESSERA_NO_FMT67").is_some_and(|v| v != "0"))
}

/// DXGI format number to the Vulkan format an image of that format is made in. Typeless formats take
/// the usual reading (float for 16 and 32 bits per channel, unorm for 8 bits and compressed).
/// `depth` is true for a resource that allows depth-stencil use.
pub fn vk_format_for(dxgi: u32, depth: bool) -> Option<vk::Format> {
    use vk::Format as F;
    Some(match dxgi {
        1 | 2 => F::R32G32B32A32_SFLOAT,
        3 => F::R32G32B32A32_UINT,
        4 => F::R32G32B32A32_SINT,
        5 | 6 => F::R32G32B32_SFLOAT,
        7 => F::R32G32B32_UINT,
        8 => F::R32G32B32_SINT,
        9 | 10 => F::R16G16B16A16_SFLOAT,
        11 => F::R16G16B16A16_UNORM,
        12 => F::R16G16B16A16_UINT,
        13 => F::R16G16B16A16_SNORM,
        14 => F::R16G16B16A16_SINT,
        15 | 16 => F::R32G32_SFLOAT,
        17 => F::R32G32_UINT,
        18 => F::R32G32_SINT,
        19..=22 => F::D32_SFLOAT_S8_UINT,
        23 | 24 => F::A2B10G10R10_UNORM_PACK32,
        25 => F::A2B10G10R10_UINT_PACK32,
        26 => F::B10G11R11_UFLOAT_PACK32,
        // DXGI R9G9B9E5_SHAREDEXP: red in bits 0..8, green 9..17, blue 18..26, shared exponent 27..31, which is Vulkan's E5B9G9R9.
        // Before this round format 67 had no Vulkan equivalent and every view of it was a null descriptor (docs/research/26).
        // `TESSERA_NO_FMT67=1` restores that, for an A/B run.
        67 if !fmt67_off() => F::E5B9G9R9_UFLOAT_PACK32,
        27 | 28 => F::R8G8B8A8_UNORM,
        29 => F::R8G8B8A8_SRGB,
        30 => F::R8G8B8A8_UINT,
        31 => F::R8G8B8A8_SNORM,
        32 => F::R8G8B8A8_SINT,
        33 | 34 => F::R16G16_SFLOAT,
        35 => F::R16G16_UNORM,
        36 => F::R16G16_UINT,
        37 => F::R16G16_SNORM,
        38 => F::R16G16_SINT,
        39 if depth => F::D32_SFLOAT,
        39 | 41 => F::R32_SFLOAT,
        40 => F::D32_SFLOAT,
        42 => F::R32_UINT,
        43 => F::R32_SINT,
        // The console's 24-bit depth is carried as 32-bit float depth with stencil: this driver has no
        // D24S8 on the hardware this was measured on, and the replay does not compare depth values bit for bit.
        44..=47 => F::D32_SFLOAT_S8_UINT,
        48 | 49 => F::R8G8_UNORM,
        50 => F::R8G8_UINT,
        51 => F::R8G8_SNORM,
        52 => F::R8G8_SINT,
        53 if depth => F::D16_UNORM,
        53 | 56 => F::R16_UNORM,
        54 => F::R16_SFLOAT,
        55 => F::D16_UNORM,
        57 => F::R16_UINT,
        58 => F::R16_SNORM,
        59 => F::R16_SINT,
        60 | 61 | 65 => F::R8_UNORM,
        62 => F::R8_UINT,
        63 => F::R8_SNORM,
        64 => F::R8_SINT,
        70..=72 => {
            if dxgi == 72 {
                F::BC1_RGBA_SRGB_BLOCK
            } else {
                F::BC1_RGBA_UNORM_BLOCK
            }
        }
        73 | 74 => F::BC2_UNORM_BLOCK,
        75 => F::BC2_SRGB_BLOCK,
        76 | 77 => F::BC3_UNORM_BLOCK,
        78 => F::BC3_SRGB_BLOCK,
        79 | 80 => F::BC4_UNORM_BLOCK,
        81 => F::BC4_SNORM_BLOCK,
        82 | 83 => F::BC5_UNORM_BLOCK,
        84 => F::BC5_SNORM_BLOCK,
        // The console's 16-bit depth with 8-bit stencil (118) and its two plane views (119, 120): the old codebase's
        // `resource.rs` `element` names them ("118-120 (16-bit depth with 8-bit stencil, two planes)"). RADV has no
        // D16_UNORM_S8_UINT (guess, as for D24S8 above), so the 32-bit float depth with stencil stands in, as for 44..=47.
        118..=120 => F::D32_SFLOAT_S8_UINT,
        // DXGI B4G4R4A4_UNORM lists channels from the least significant bit (blue) to the most (alpha), which is
        // Vulkan's A4R4G4B4 (the old codebase's `element` has 115 as a 2-byte colour format). Core in Vulkan 1.3.
        115 => F::A4R4G4B4_UNORM_PACK16,
        85 => F::B5G6R5_UNORM_PACK16,
        86 => F::B5G5R5A1_UNORM_PACK16,
        87 | 88 | 90 => F::B8G8R8A8_UNORM,
        91 => F::B8G8R8A8_SRGB,
        94 | 95 => F::BC6H_UFLOAT_BLOCK,
        96 => F::BC6H_SFLOAT_BLOCK,
        97 | 98 => F::BC7_UNORM_BLOCK,
        99 => F::BC7_SRGB_BLOCK,
        _ => return None,
    })
}

/// DXGI format number to Vulkan format for formats used by pipelines and views (no resource context).
pub fn vk_format(dxgi: u32) -> Option<vk::Format> {
    vk_format_for(dxgi, matches!(dxgi, 40 | 45 | 55))
}

/// A short name of a Vulkan format for messages and file names.
pub fn format_label(f: vk::Format) -> String {
    use vk::Format as F;
    let n = match f {
        F::R8G8B8A8_UNORM => "R8G8B8A8_UNORM",
        F::R8G8B8A8_SRGB => "R8G8B8A8_SRGB",
        F::B8G8R8A8_UNORM => "B8G8R8A8_UNORM",
        F::B8G8R8A8_SRGB => "B8G8R8A8_SRGB",
        F::R16G16B16A16_SFLOAT => "R16G16B16A16_SFLOAT",
        F::R32G32B32A32_SFLOAT => "R32G32B32A32_SFLOAT",
        F::A2B10G10R10_UNORM_PACK32 => "A2B10G10R10_UNORM",
        F::B10G11R11_UFLOAT_PACK32 => "B10G11R11_UFLOAT",
        F::R16G16_SFLOAT => "R16G16_SFLOAT",
        F::R32_SFLOAT => "R32_SFLOAT",
        F::R32_UINT => "R32_UINT",
        F::R16_UNORM => "R16_UNORM",
        F::R16_SFLOAT => "R16_SFLOAT",
        F::R8_UNORM => "R8_UNORM",
        F::R8_UINT => "R8_UINT",
        F::R16_UINT => "R16_UINT",
        F::R8G8_UNORM => "R8G8_UNORM",
        F::R32G32_UINT => "R32G32_UINT",
        F::R32G32_SFLOAT => "R32G32_SFLOAT",
        F::R32G32B32A32_UINT => "R32G32B32A32_UINT",
        F::B5G5R5A1_UNORM_PACK16 => "B5G5R5A1_UNORM",
        F::A4R4G4B4_UNORM_PACK16 => "A4R4G4B4_UNORM",
        F::D32_SFLOAT => "D32_SFLOAT",
        F::D32_SFLOAT_S8_UINT => "D32_SFLOAT_S8_UINT",
        F::D16_UNORM => "D16_UNORM",
        F::BC1_RGBA_UNORM_BLOCK => "BC1",
        F::BC7_UNORM_BLOCK => "BC7",
        _ => return format!("VkFormat{}", f.as_raw()),
    };
    n.to_string()
}

/// True for the depth formats.
pub fn is_depth_format(f: vk::Format) -> bool {
    matches!(f, vk::Format::D32_SFLOAT | vk::Format::D32_SFLOAT_S8_UINT | vk::Format::D24_UNORM_S8_UINT | vk::Format::D16_UNORM)
}

/// True for the depth formats that also have stencil.
pub fn has_stencil(f: vk::Format) -> bool {
    matches!(f, vk::Format::D32_SFLOAT_S8_UINT | vk::Format::D24_UNORM_S8_UINT)
}

/// Bytes per pixel (or per block) of the formats a presented or dumped image may have.
pub fn bytes_per_pixel(f: vk::Format) -> u32 {
    match f {
        vk::Format::R32G32B32A32_SFLOAT | vk::Format::R32G32B32A32_UINT => 16,
        vk::Format::R16G16B16A16_SFLOAT | vk::Format::R16G16B16A16_UNORM | vk::Format::R32G32_UINT | vk::Format::R32G32_SFLOAT => 8,
        vk::Format::R32_SFLOAT | vk::Format::D32_SFLOAT | vk::Format::R32_UINT => 4,
        vk::Format::R8_UNORM | vk::Format::R8_UINT => 1,
        vk::Format::R16_UNORM | vk::Format::R16_SFLOAT | vk::Format::R16_UINT | vk::Format::D16_UNORM | vk::Format::R8G8_UNORM | vk::Format::B5G5R5A1_UNORM_PACK16 | vk::Format::A4R4G4B4_UNORM_PACK16 => 2,
        _ => 4,
    }
}

/// What a cached view of an image is.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ViewKey {
    /// View format.
    pub format: vk::Format,
    /// View type.
    pub ty: vk::ImageViewType,
    /// First mip.
    pub base_mip: u32,
    /// Mips.
    pub mips: u32,
    /// First layer.
    pub base_layer: u32,
    /// Layers.
    pub layers: u32,
    /// Aspect (raw bits).
    pub aspect: u32,
    /// Sampled channel selection, in RGBA order. Attachments and storage views use identity.
    pub components: [vk::ComponentSwizzle; 4],
}

/// An image the renderer made for a texture, render target or depth target.
pub struct ImageObj {
    /// The image.
    pub image: vk::Image,
    /// Vulkan format.
    pub format: vk::Format,
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Depth of a 3D texture, else 1.
    pub depth: u32,
    /// Array layers.
    pub layers: u32,
    /// Mip levels.
    pub mips: u32,
    /// Aspect of full views.
    pub aspect: vk::ImageAspectFlags,
    /// True for depth formats.
    pub is_depth: bool,
    /// True for a 3D image.
    pub is_3d: bool,
    /// The creation record's resource flags.
    pub flags: u32,
    /// Samples per texel (1, 2, 4 or 8).
    pub samples: u32,
    /// The texel contents were converted from memory and uploaded.
    pub uploaded: Cell<bool>,
    /// Moved out of `UNDEFINED` to `GENERAL`.
    pub transitioned: Cell<bool>,
    /// A render target or depth target, drawn to by a draw or dispatch, in the last submission that did.
    pub drawn_to: Cell<bool>,
    /// Where its memory is in the image heap.
    place: Option<Place>,
    views: RefCell<HashMap<ViewKey, vk::ImageView>>,
    /// The colour twins of a 16-bit depth-with-stencil image the title also writes as unordered access (`depth_twin.rs`,
    /// `TESSERA_DEPTH_TWIN=1`).
    pub(crate) twin: Option<Box<crate::depth_twin::Twin>>,
    /// Cleared to zero when it is moved to the general layout (the twins, so a pass before any shader wrote them copies
    /// zeros, not undefined memory).
    pub(crate) clear_first: bool,
}

impl ImageObj {
    /// An image object with a null handle, for tests that only track the object.
    #[cfg(test)]
    pub(crate) fn bare() -> ImageObj {
        ImageObj {
            image: vk::Image::null(),
            format: vk::Format::UNDEFINED,
            width: 1,
            height: 1,
            depth: 1,
            layers: 1,
            mips: 1,
            aspect: vk::ImageAspectFlags::COLOR,
            is_depth: false,
            is_3d: false,
            flags: 0,
            samples: 1,
            uploaded: Cell::new(false),
            transitioned: Cell::new(false),
            drawn_to: Cell::new(false),
            place: None,
            views: RefCell::new(HashMap::new()),
            twin: None,
            clear_first: false,
        }
    }

    /// The view of `key`, made on first use.
    pub fn view(&self, dev: &RenderDevice, key: ViewKey) -> Result<vk::ImageView, String> {
        if let Some(v) = self.views.borrow().get(&key) {
            return Ok(*v);
        }
        let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::from_raw(key.aspect)).base_mip_level(key.base_mip).level_count(key.mips).base_array_layer(key.base_layer).layer_count(key.layers);
        let [r, g, b, a] = key.components;
        let ci = vk::ImageViewCreateInfo::default()
            .image(self.image)
            .view_type(key.ty)
            .format(key.format)
            .components(vk::ComponentMapping { r, g, b, a })
            .subresource_range(range);
        // SAFETY: the image is live; the view is destroyed with the image.
        let v = unsafe { dev.dev().create_image_view(&ci, None) }.map_err(|e| format!("vkCreateImageView {} type {}: {e}", format_label(key.format), key.ty.as_raw()))?;
        self.views.borrow_mut().insert(key, v);
        Ok(v)
    }

    /// The default view of the whole image (every mip and layer, the image's own format).
    pub fn full_view(&self, dev: &RenderDevice) -> Result<vk::ImageView, String> {
        let ty = if self.is_3d {
            vk::ImageViewType::TYPE_3D
        } else if self.layers > 1 {
            vk::ImageViewType::TYPE_2D_ARRAY
        } else {
            vk::ImageViewType::TYPE_2D
        };
        self.view(dev, ViewKey { format: self.format, ty, base_mip: 0, mips: self.mips, base_layer: 0, layers: self.layers, aspect: self.aspect.as_raw(), components: Default::default() })
    }

    /// A view for attachment use: mip 0, layer 0.
    pub fn attachment_view(&self, dev: &RenderDevice) -> Result<vk::ImageView, String> {
        let aspect = if self.is_depth { vk::ImageAspectFlags::DEPTH | if has_stencil(self.format) { vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::empty() } } else { vk::ImageAspectFlags::COLOR };
        self.view(dev, ViewKey { format: self.format, ty: vk::ImageViewType::TYPE_2D, base_mip: 0, mips: 1, base_layer: 0, layers: 1, aspect: aspect.as_raw(), components: Default::default() })
    }
}

/// A resource: its creation record. Its image, if it is a texture, is made on first use.
pub struct ResourceObj {
    /// The record.
    pub desc: CreateResource,
}

/// What a view table entry means.
#[derive(Clone, Debug)]
pub struct ViewDef {
    /// The generation the entry is valid for.
    pub generation: u32,
    /// A `view_kind`.
    pub kind: u32,
    /// The resource.
    pub resource: ObjectId,
    /// The counter resource.
    pub counter: ObjectId,
    /// The description words.
    pub desc: Vec<u32>,
    /// True when the trace gave a description.
    pub has_desc: bool,
}

/// A command signature as the trace defines it.
#[derive(Clone, Debug)]
pub struct SignatureDef {
    /// Bytes between two commands.
    pub stride: u32,
    /// The argument type words in order (D3D12 `D3D12_INDIRECT_ARGUMENT_TYPE` numbering plus the console's).
    pub args: Vec<u32>,
}

/// Placed images by (address, resource description words).
type PlacedImages = HashMap<(u64, [u32; 14]), Option<Rc<ImageObj>>>;

/// What image memory went to: the driver's size for each image made, by class, next to the estimate the texture budget charges.
#[derive(Default, Clone, Debug)]
pub struct ImageTally {
    /// Sampled textures (neither render nor depth flag): images, driver bytes, estimated bytes (`reach::host_bytes`).
    pub textures: (u64, u64, u64),
    /// Of those, images whose (address, format, width, height) an earlier image already had: images, driver bytes.
    pub texture_repeats: (u64, u64),
    /// Render targets: images, driver bytes, estimated bytes (`reach::target_bytes`).
    pub targets: (u64, u64, u64),
    /// Depth targets: images, driver bytes, estimated bytes.
    pub depth: (u64, u64, u64),
    keys: std::collections::HashSet<(u64, u32, u64, u32)>,
}

/// The objects of the trace.
#[derive(Default)]
pub struct Objects {
    /// Resources by id.
    pub resources: crate::fasthash::FastMap<ObjectId, ResourceObj>,
    /// Descriptor heaps by id.
    pub heaps: crate::fasthash::FastMap<ObjectId, CreateDescriptorHeap>,
    /// Command signatures by id.
    pub signatures: crate::fasthash::FastMap<ObjectId, SignatureDef>,
    /// Address ranges of buffers created with the unordered-access flag (the GPU may write them).
    pub uav_buffers: crate::indirect::WrittenSet,
    /// The view table: index to the latest definition.
    pub views: Vec<Option<ViewDef>>,
    /// Description words held by the entries of `views`, for the memory line.
    pub view_words: u64,
    /// Shapes of placed views.
    pub shapes: HashMap<u32, DefineShape>,
    /// Counts of objects by kind of creation record, for the report.
    pub created: [u64; 16],
    /// Buffer resources by first byte: (length, id), for root views that carry no length.
    pub buffers: BTreeMap<u64, (u64, ObjectId)>,
    /// Texture resources by first byte, for the placed views that name the same memory (`placed_alias`).
    pub tex_by_addr: crate::fasthash::FastMap<u64, Vec<ObjectId>>,
    /// Failures to make a host object, grouped by reason, with counts.
    pub failures_by_reason: RefCell<BTreeMap<String, u64>>,
    /// Failures with the first few messages.
    pub failures: Vec<String>,
    images: RefCell<crate::fasthash::FastMap<ObjectId, Option<Rc<ImageObj>>>>,
    placed: RefCell<PlacedImages>,
    heap: RefCell<ImageHeap<vk::DeviceMemory>>,
    pending: RefCell<Vec<Rc<ImageObj>>>,
    /// Images made so far and their bytes.
    pub images_made: Cell<(u64, u64)>,
    /// Image memory by class.
    pub tally: RefCell<ImageTally>,
    /// The depth twin's converter pipeline, made at the first pass (`None` inside: it could not be made).
    pub(crate) twin_kit: std::cell::OnceCell<Option<crate::depth_twin::Kit>>,
}

impl Objects {
    /// The resource `id`.
    pub fn resource(&self, id: ObjectId) -> Option<&ResourceObj> {
        self.resources.get(&id)
    }

    /// True when `id` names a buffer resource.
    pub fn is_buffer(&self, id: ObjectId) -> bool {
        self.resources.get(&id).is_some_and(|r| r.desc.dimension == 1)
    }

    /// Defines view table entry `index`.
    pub fn define_view(&mut self, index: u32, def: ViewDef) {
        let i = index as usize;
        if self.views.len() <= i {
            self.views.resize(i + 1, None);
        }
        self.view_words += def.desc.len() as u64;
        if let Some(old) = self.views[i].replace(def) {
            self.view_words -= old.desc.len() as u64;
        }
    }

    /// The table entry `index` if its generation is `generation`.
    pub fn view(&self, index: u32, generation: u32) -> Option<&ViewDef> {
        self.views.get(index as usize)?.as_ref().filter(|v| v.generation == generation)
    }

    /// Records a command signature.
    pub fn define_signature(&mut self, id: ObjectId, c: &CreateCommandSignature<'_>) {
        self.signatures.insert(id, SignatureDef { stride: c.stride, args: c.arguments.iter().map(|a| a.fields[0]).collect() });
    }

    /// Notes a resource. Buffers are indexed by address; textures get an image when first used.
    pub fn create_resource(&mut self, id: ObjectId, c: CreateResource) {
        if matches!(c.dimension, 2..=4) && c.address != 0 {
            self.tex_by_addr.entry(c.address).or_default().push(id);
        }
        if c.dimension == 1 && c.address != 0 {
            self.buffers.insert(c.address, (c.width, id));
            if c.flags & 4 != 0 {
                self.uav_buffers.add(c.address, c.width);
            }
        }
        self.resources.insert(id, ResourceObj { desc: c });
    }

    /// The buffer resource that holds `address`, as (first byte, length).
    pub fn buffer_containing(&self, address: u64) -> Option<(u64, u64)> {
        let (start, (len, _)) = self.buffers.range(..=address).next_back()?;
        (address < start + len).then_some((*start, *len))
    }

    fn fail(&self, why: String) {
        *self.failures_by_reason.borrow_mut().entry(why).or_default() += 1;
    }

    /// The image of texture resource `id`, made now if it was not. `None` for buffers and for textures
    /// this build cannot make (counted in `failures_by_reason`).
    pub fn image(&self, dev: &RenderDevice, id: ObjectId) -> Option<Rc<ImageObj>> {
        if let Some(i) = self.images.borrow().get(&id) {
            return i.clone();
        }
        let r = self.resources.get(&id)?;
        if !matches!(r.desc.dimension, 2..=4) {
            return None;
        }
        let made = match self.make_image(dev, &r.desc) {
            Ok(i) => Some(Rc::new(i)),
            Err(m) => {
                self.fail(m);
                None
            }
        };
        if let Some(i) = &made {
            self.push_pending(i);
        }
        self.images.borrow_mut().insert(id, made.clone());
        made
    }

    /// The image of resource `id` if it has been made (nothing is made).
    pub fn existing_image(&self, id: ObjectId) -> Option<Rc<ImageObj>> {
        self.images.borrow().get(&id).and_then(|i| i.clone())
    }

    /// The image of a texture the title placed at `address` without a resource object, described by the
    /// resource description words (14 words, `D3D12_RESOURCE_DESC`).
    pub fn placed_image(&self, dev: &RenderDevice, address: u64, words: &[u32; 14]) -> Option<Rc<ImageObj>> {
        let key = (address, *words);
        if let Some(i) = self.placed.borrow().get(&key) {
            return i.clone();
        }
        let c = resource_from_words(address, words);
        let made = match self.make_image(dev, &c) {
            Ok(i) => Some(Rc::new(i)),
            Err(m) => {
                self.fail(format!("placed view: {m}"));
                None
            }
        };
        if let Some(i) = &made {
            self.push_pending(i);
        }
        self.placed.borrow_mut().insert(key, made.clone());
        made
    }

    /// The texture resource whose image a placed view of `words` at `address` must share: the title wrote that memory through the
    /// resource (a render target or a UAV) and reads it through the placed view, usually as another format of the same texel size
    /// (research/26: R32_UINT written by compute, read as R9G9B9E5). `None` when there is none or `TESSERA_NO_PLACED_ALIAS=1`.
    pub fn placed_alias(&self, address: u64, words: &[u32; 14]) -> Option<ObjectId> {
        static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *OFF.get_or_init(|| std::env::var_os("TESSERA_NO_PLACED_ALIAS").is_some_and(|v| v != "0")) {
            return None;
        }
        let c = resource_from_words(address, words);
        self.tex_by_addr.get(&address)?.iter().rev().copied().find(|id| self.resources.get(id).is_some_and(|r| alias_matches(&r.desc, &c)))
    }

    /// With `TESSERA_DEPTH_TWIN=1`: the twinned depth resource (`depth_twin::twinnable`) whose memory a placed view of `words` at
    /// `address` names (same address, dimension, width and height), so that the view shares that resource's image and twin as the
    /// depth binds do. [`alias_matches`] leaves depth resources out, so without this a placed UAV of that memory would get an image
    /// and a twin of its own that no depth bind converts.
    pub fn depth_alias(&self, address: u64, words: &[u32; 14]) -> Option<ObjectId> {
        self.depth_alias_if(crate::depth_twin::enabled(), address, words)
    }

    fn depth_alias_if(&self, on: bool, address: u64, words: &[u32; 14]) -> Option<ObjectId> {
        if !on {
            return None;
        }
        let v = resource_from_words(address, words);
        self.tex_by_addr.get(&address)?.iter().rev().copied().find(|id| {
            self.resources.get(id).is_some_and(|r| crate::depth_twin::twinnable(&r.desc) && r.desc.dimension == v.dimension && r.desc.width == v.width && r.desc.height == v.height)
        })
    }

    /// The resource record behind a placed texture view's description words.
    pub fn placed_desc(address: u64, words: &[u32; 14]) -> CreateResource {
        resource_from_words(address, words)
    }

    /// Notes a new image, and its twins, for the move to the general layout.
    fn push_pending(&self, i: &Rc<ImageObj>) {
        let mut p = self.pending.borrow_mut();
        p.push(i.clone());
        if let Some(t) = &i.twin {
            p.push(t.plane.clone());
            p.push(t.stencil.clone());
        }
    }

    /// Images made and not yet moved to the general layout.
    pub fn take_pending(&self) -> Vec<Rc<ImageObj>> {
        std::mem::take(&mut *self.pending.borrow_mut())
    }

    /// Bytes of image memory handed out.
    pub fn image_bytes(&self) -> u64 {
        self.heap.borrow().handed_out()
    }

    /// The image heap's counters (live bytes, blocks, free ranges, images made and released, reuses).
    pub fn image_heap_stats(&self) -> crate::image_heap::Stats {
        self.heap.borrow().stats()
    }

    /// Bytes of the device memory blocks the images live in (what the driver was asked for).
    pub fn image_block_bytes(&self) -> u64 {
        self.heap.borrow().stats().block_bytes
    }

    fn alloc(&self, dev: &RenderDevice, req: vk::MemoryRequirements) -> Result<(vk::DeviceMemory, u64, Place), String> {
        let mut h = self.heap.borrow_mut();
        // Debugging aid for card runs shared with other work: TESSERA_IMAGE_BUDGET_GIB=n refuses an image that would take the
        // renderer's image memory above n GiB (the image then counts as one this build cannot make, with that reason).
        static BUDGET: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let budget = *BUDGET.get_or_init(|| std::env::var("TESSERA_IMAGE_BUDGET_GIB").ok().and_then(|v| v.parse::<f64>().ok()).map(|g| (g * (1u64 << 30) as f64) as u64));
        if budget.is_some_and(|b| h.handed_out() + req.size > b) {
            return Err(format!("image memory budget of {} bytes reached (TESSERA_IMAGE_BUDGET_GIB)", budget.unwrap_or(0)));
        }
        let ty = dev.gpu.find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::empty()).ok_or("no device local memory type for an image")?;
        let size = req.size;
        if let Some(f) = h.alloc(ty, size, req.alignment) {
            return Ok((f.memory, f.place.offset, f.place));
        }
        let bsize = ImageHeap::<vk::DeviceMemory>::block_size_for(size);
        // SAFETY: plain allocation on a live device; blocks are freed when their last image is released (`release_resource`) or in `destroy_all`.
        let memory = unsafe { dev.dev().allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(bsize).memory_type_index(ty), None) }.map_err(|e| format!("vkAllocateMemory (image block of {bsize} bytes): {e}"))?;
        let f = h.alloc_in_new_block(memory, ty, bsize, size);
        Ok((memory, 0, f.place))
    }

    fn make_image(&self, dev: &RenderDevice, c: &CreateResource) -> Result<ImageObj, String> {
        let depth_use = c.flags & 2 != 0;
        let format = vk_format_for(c.format, depth_use).ok_or_else(|| format!("format {} has no Vulkan equivalent here", c.format))?;
        let is_depth = is_depth_format(format);
        let aspect = if is_depth {
            if has_stencil(format) { vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::DEPTH }
        } else {
            vk::ImageAspectFlags::COLOR
        };
        let (ty, depth, layers) = match c.dimension {
            2 => (vk::ImageType::TYPE_1D, 1, c.depth_or_array_size.max(1)),
            4 => (vk::ImageType::TYPE_3D, c.depth_or_array_size.max(1), 1),
            _ => (vk::ImageType::TYPE_2D, 1, c.depth_or_array_size.max(1)),
        };
        let max_mips = 64 - c.width.max(u64::from(c.height)).max(u64::from(depth)).leading_zeros();
        let mips = c.mip_levels.clamp(1, max_mips.max(1));
        let mut usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
        if is_depth {
            usage |= vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT;
        } else if c.flags & 1 != 0 {
            usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
        }
        if c.flags & 4 != 0 && !is_depth {
            usage |= vk::ImageUsageFlags::STORAGE;
        }
        // 2D arrays whose layer count is a multiple of six may be viewed as cubes.
        let mut create_flags = vk::ImageCreateFlags::MUTABLE_FORMAT;
        if ty == vk::ImageType::TYPE_2D && c.width == u64::from(c.height) && layers >= 6 {
            create_flags |= vk::ImageCreateFlags::CUBE_COMPATIBLE;
        }
        if ty == vk::ImageType::TYPE_3D {
            create_flags |= vk::ImageCreateFlags::TYPE_2D_ARRAY_COMPATIBLE;
        }
        let ici = vk::ImageCreateInfo::default()
            .flags(create_flags)
            .image_type(ty)
            .format(format)
            .extent(vk::Extent3D { width: c.width as u32, height: c.height.max(1), depth })
            .mip_levels(mips)
            .array_layers(layers)
            .samples(match c.sample_count {
                2 => vk::SampleCountFlags::TYPE_2,
                4 => vk::SampleCountFlags::TYPE_4,
                8 => vk::SampleCountFlags::TYPE_8,
                _ => vk::SampleCountFlags::TYPE_1,
            })
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let (image, place, size) = self.create_bound(dev, &ici, format)?;
        {
            let mut t = self.tally.borrow_mut();
            if is_depth {
                t.depth = (t.depth.0 + 1, t.depth.1 + size, t.depth.2 + crate::reach::target_bytes(c, format));
            } else if c.flags & 1 != 0 {
                t.targets = (t.targets.0 + 1, t.targets.1 + size, t.targets.2 + crate::reach::target_bytes(c, format));
            } else {
                t.textures = (t.textures.0 + 1, t.textures.1 + size, t.textures.2 + crate::reach::host_bytes(c).unwrap_or(0));
                if !t.keys.insert((c.address, c.format, c.width, c.height)) {
                    t.texture_repeats = (t.texture_repeats.0 + 1, t.texture_repeats.1 + size);
                }
            }
        }
        let mut img = ImageObj {
            image,
            format,
            width: c.width as u32,
            height: c.height.max(1),
            depth,
            layers,
            mips,
            aspect,
            is_depth,
            is_3d: ty == vk::ImageType::TYPE_3D,
            flags: c.flags,
            samples: if matches!(c.sample_count, 2 | 4 | 8) { c.sample_count } else { 1 },
            uploaded: Cell::new(false),
            transitioned: Cell::new(false),
            drawn_to: Cell::new(false),
            place: Some(place),
            views: RefCell::new(HashMap::new()),
            twin: None,
            clear_first: false,
        };
        if is_depth && crate::depth_twin::enabled() && crate::depth_twin::twinnable(c) {
            match self.make_twin(dev, &img) {
                Ok(t) => {
                    img.twin = Some(Box::new(t));
                    crate::depth_twin::note_made(true);
                }
                Err(m) => {
                    // The depth image stays, without a twin: its UAVs stay refused as before.
                    self.fail(format!("depth twin: {m}"));
                    crate::depth_twin::note_made(false);
                }
            }
        }
        Ok(img)
    }

    /// Makes an image of `ici` and binds it to memory from the image heap: (image, place, bytes).
    fn create_bound(&self, dev: &RenderDevice, ici: &vk::ImageCreateInfo<'_>, format: vk::Format) -> Result<(vk::Image, Place, u64), String> {
        let d = dev.dev();
        // SAFETY: plain creation calls on a live device; the image is destroyed in `destroy_all` or `release_resource`.
        unsafe {
            let image = d.create_image(ici, None).map_err(|e| format!("vkCreateImage {}: {e}", format_label(format)))?;
            let req = d.get_image_memory_requirements(image);
            let (memory, offset, place) = match self.alloc(dev, req) {
                Ok(x) => x,
                Err(m) => {
                    d.destroy_image(image, None);
                    return Err(m);
                }
            };
            if let Err(e) = d.bind_image_memory(image, memory, offset) {
                d.destroy_image(image, None);
                // The range was never bound to a live image: it goes back (the old code kept it as lost space).
                if let Some(m) = self.heap.borrow_mut().release(place) {
                    d.free_memory(m, None);
                }
                return Err(format!("vkBindImageMemory: {e}"));
            }
            let (n, b) = self.images_made.get();
            self.images_made.set((n + 1, b + req.size));
            Ok((image, place, req.size))
        }
    }

    /// A 2D colour image with storage use, of `parent`'s size, mips and layers: a twin.
    fn twin_image(&self, dev: &RenderDevice, parent: &ImageObj, format: vk::Format) -> Result<ImageObj, String> {
        let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
        let ici = vk::ImageCreateInfo::default()
            .flags(vk::ImageCreateFlags::MUTABLE_FORMAT)
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width: parent.width, height: parent.height, depth: 1 })
            .mip_levels(parent.mips)
            .array_layers(parent.layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let (image, place, _) = self.create_bound(dev, &ici, format)?;
        Ok(ImageObj {
            image,
            format,
            width: parent.width,
            height: parent.height,
            depth: 1,
            layers: parent.layers,
            mips: parent.mips,
            aspect: vk::ImageAspectFlags::COLOR,
            is_depth: false,
            is_3d: false,
            flags: 4,
            samples: 1,
            uploaded: Cell::new(false),
            transitioned: Cell::new(false),
            drawn_to: Cell::new(false),
            place: Some(place),
            views: RefCell::new(HashMap::new()),
            twin: None,
            clear_first: true,
        })
    }

    /// The twins of depth image `parent` (`depth_twin.rs`): R16_UNORM for the depth plane, R8_UINT for the stencil plane.
    fn make_twin(&self, dev: &RenderDevice, parent: &ImageObj) -> Result<crate::depth_twin::Twin, String> {
        let plane = self.twin_image(dev, parent, vk::Format::R16_UNORM)?;
        let stencil = match self.twin_image(dev, parent, vk::Format::R8_UINT) {
            Ok(s) => s,
            Err(m) => {
                self.free_image(dev, &plane);
                return Err(m);
            }
        };
        let (plane, stencil) = (Rc::new(plane), Rc::new(stencil));
        crate::depth_twin::Twin::new(dev, plane.clone(), stencil.clone(), parent.width, parent.height, parent.mips, parent.layers).inspect_err(|_| {
            self.free_image(dev, &plane);
            self.free_image(dev, &stencil);
        })
    }

    /// Destroys an image (its views and twins too) and gives its memory, and its twins', back to the heap.
    fn free_image(&self, dev: &RenderDevice, img: &ImageObj) {
        destroy_image(dev, img);
        let twins = img.twin.as_deref().map(|t| [t.plane.place, t.stencil.place]);
        for place in std::iter::once(img.place).chain(twins.into_iter().flatten()).flatten() {
            // The images are destroyed above, so no image is bound to the range any more; the caller applies a release only after
            // the submissions that may use the image have finished (`Engine::retire_ready`, `release_now`).
            if let Some(memory) = self.heap.borrow_mut().release(place) {
                // SAFETY: the block holds no live image (the heap counted them), and nothing pending uses images bound in it.
                unsafe { dev.dev().free_memory(memory, None) };
            }
        }
    }

    /// Destroys the host object of a released resource and gives its image memory back to the heap (reused by a later image, or the
    /// block returned to the device when it is empty; `TESSERA_IMAGE_REUSE=0` keeps the memory in its block as before).
    pub fn release_resource(&mut self, dev: &RenderDevice, id: ObjectId) {
        self.resources.remove(&id);
        let img = self.images.borrow_mut().remove(&id);
        if let Some(Some(img)) = img {
            let twins: Vec<Rc<ImageObj>> = img.twin.as_deref().map(|t| vec![t.plane.clone(), t.stencil.clone()]).unwrap_or_default();
            self.pending.borrow_mut().retain(|p| !Rc::ptr_eq(p, &img) && !twins.iter().any(|t| Rc::ptr_eq(p, t)));
            self.free_image(dev, &img);
        }
    }

    /// Destroys every image and every block.
    pub fn destroy_all(&mut self, dev: &RenderDevice) {
        for (_, i) in self.images.borrow_mut().drain() {
            if let Some(i) = i {
                destroy_image(dev, &i);
            }
        }
        for (_, i) in self.placed.borrow_mut().drain() {
            if let Some(i) = i {
                destroy_image(dev, &i);
            }
        }
        self.pending.borrow_mut().clear();
        self.twin_kit.take();
        if crate::depth_twin::enabled() {
            crate::depth_twin::log_totals();
        }
        for memory in self.heap.borrow_mut().drain_blocks() {
            // SAFETY: every image bound in the block was destroyed above; the device is idle.
            unsafe { dev.dev().free_memory(memory, None) };
        }
    }
}

/// Destroys an image's views and the image, and its twins and their buffer (`depth_twin.rs`). Memory goes back to the heap
/// in the callers.
fn destroy_image(dev: &RenderDevice, img: &ImageObj) {
    let d = dev.dev();
    // SAFETY: the image and its views were made here; the replay waits for each submission before it
    // applies the next record, so no work that uses them is pending.
    unsafe {
        for (_, v) in img.views.borrow_mut().drain() {
            d.destroy_image_view(v, None);
        }
        d.destroy_image(img.image, None);
    }
    if let Some(t) = &img.twin {
        destroy_image(dev, &t.plane);
        destroy_image(dev, &t.stencil);
        t.destroy(dev);
    }
}

/// True when a placed view described by `v` names the memory of the written texture `r`: same address (the caller's), dimension, size and
/// texel size, no multisampling, no depth, and `r` can be written by the GPU (render target or unordered access).
pub fn alias_matches(r: &CreateResource, v: &CreateResource) -> bool {
    let bytes = |f: u32| victory_formats::texture::format(f).map(|x| (x.bytes, x.block, x.stencil));
    r.address == v.address
        && r.dimension == v.dimension
        && r.width == v.width
        && r.height == v.height
        && r.depth_or_array_size == v.depth_or_array_size
        && r.sample_count <= 1
        && v.sample_count <= 1
        && r.flags & 7 != 0
        && r.flags & 2 == 0
        && bytes(r.format).is_some()
        && bytes(r.format) == bytes(v.format)
}

/// A resource record from the 14 words of a `D3D12_RESOURCE_DESC` (Dimension, Alignment (8 bytes), Width
/// (8 bytes), Height, DepthOrArraySize (low 16) and MipLevels (high 16), Format, Count, Quality, Layout,
/// Flags) and an address.
pub fn resource_from_words(address: u64, w: &[u32; 14]) -> CreateResource {
    CreateResource {
        how: 2,
        dimension: w[0],
        alignment: u64::from(w[2]) | u64::from(w[3]) << 32,
        width: u64::from(w[4]) | u64::from(w[5]) << 32,
        height: w[6],
        depth_or_array_size: w[7] & 0xffff,
        mip_levels: w[7] >> 16,
        format: w[8],
        sample_count: w[9],
        sample_quality: w[10],
        layout: w[11],
        flags: w[12],
        heap_kind: 0,
        cpu_pages: 0,
        pool: 0,
        heap_flags: 0,
        initial_state: 0,
        heap: ObjectId::NULL,
        heap_offset: 0,
        address,
        size: 0,
        clear_present: 0,
        clear: [0; 5],
    }
}

/// Moves new images to the general layout in `cb`.
pub fn record_transitions(dev: &RenderDevice, images: &[Rc<ImageObj>], cb: vk::CommandBuffer) {
    let mut barriers = Vec::with_capacity(images.len());
    let mut clears = Vec::new();
    for img in images {
        if img.transitioned.replace(true) {
            continue;
        }
        if img.clear_first {
            clears.push(img);
        }
        barriers.push(
            vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(img.image)
                .subresource_range(vk::ImageSubresourceRange::default().aspect_mask(img.aspect).level_count(img.mips).layer_count(img.layers)),
        );
    }
    if barriers.is_empty() {
        return;
    }
    let info = vk::DependencyInfo::default().image_memory_barriers(&barriers);
    // SAFETY: `cb` is recording and the images are live.
    unsafe { dev.dev().cmd_pipeline_barrier2(cb, &info) };
    // Twins start as zeros (`ImageObj::clear_first`); the barrier above made them general.
    for img in &clears {
        let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(img.mips).layer_count(img.layers);
        // SAFETY: `cb` is recording outside rendering; the image is live, in the general layout, with transfer destination use.
        unsafe { dev.dev().cmd_clear_color_image(cb, img.image, vk::ImageLayout::GENERAL, &vk::ClearColorValue { uint32: [0; 4] }, &[range]) };
    }
    if !clears.is_empty() {
        let mb = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
        // SAFETY: as above.
        unsafe { dev.dev().cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb)) };
    }
}

#[cfg(test)]
mod depth_twin_tests {
    use super::*;

    /// The 14 resource description words of a 2D texture (`resource_from_words` order).
    fn words(format: u32, flags: u32, width: u32, height: u32) -> [u32; 14] {
        let mut w = [0u32; 14];
        w[0] = 3;
        w[4] = width;
        w[6] = height;
        w[7] = 1 | 1 << 16;
        w[8] = format;
        w[9] = 1;
        w[12] = flags;
        w
    }

    #[test]
    fn a_placed_view_of_twinned_depth_memory_names_the_resource_only_with_the_twin_on() {
        let mut o = Objects::default();
        o.create_resource(ObjectId(7), resource_from_words(0x10_0000, &words(118, 6, 64, 32)));
        // A view of the stencil plane (format 120) of the same memory: same address and size.
        let view = words(120, 4, 64, 32);
        assert_eq!(o.depth_alias_if(true, 0x10_0000, &view), Some(ObjectId(7)));
        assert_eq!(o.depth_alias_if(false, 0x10_0000, &view), None);
        // Another size or address is not the same image.
        assert_eq!(o.depth_alias_if(true, 0x10_0000, &words(120, 4, 32, 32)), None);
        assert_eq!(o.depth_alias_if(true, 0x20_0000, &view), None);
        // A depth resource the title does not write as unordered access has no twin to share.
        o.create_resource(ObjectId(8), resource_from_words(0x30_0000, &words(118, 2, 64, 32)));
        assert_eq!(o.depth_alias_if(true, 0x30_0000, &view), None);
        // The colour alias rule still leaves depth resources out.
        assert_eq!(o.placed_alias(0x10_0000, &view), None);
    }
}

