//! tessera's Vulkan binding layout for the shaders of decision D7.
//!
//! The translator (`victory-shader`) writes DXIL for a D3D12 contract (`docs/research/02-shader-reuse.md`,
//! section 2): user data in `b0, space 0`, descriptors by `ResourceDescriptorHeap[i]` and
//! `SamplerDescriptorHeap[i]`, immediate samplers `s<n>, space 0`, root views `b|t|u<i>, space 1`, and the
//! reserved views `t255`, `t254`, `u253` in space 1. dxil-spirv turns every access into a variable at a
//! (set, binding) that [`Layout::map`] picks through the remap callbacks. This module is that choice. It
//! has no dependency on the library, so it is built and tested without it.
//!
//! # The choice
//!
//! | What the DXIL says | Vulkan | Numbers |
//! |---|---|---|
//! | `ResourceDescriptorHeap[i]` read as a texture SRV | runtime array of `SAMPLED_IMAGE`, binding 0 of set 0 | [`Layout::SET_SRV_TEXTURE`] |
//! | ... as a typed buffer SRV | `UNIFORM_TEXEL_BUFFER` array, set 1 | [`Layout::SET_SRV_TYPED`] |
//! | `SamplerDescriptorHeap[i]` | `SAMPLER` array, set 2 | [`Layout::SET_SAMPLER`] |
//! | ... as a texture UAV | `STORAGE_IMAGE` array, set 3 | [`Layout::SET_UAV_TEXTURE`] |
//! | ... as a typed buffer UAV | `STORAGE_TEXEL_BUFFER` array, set 4 | [`Layout::SET_UAV_TYPED`] |
//! | ... as a CBV | `UNIFORM_BUFFER` array, set 5 | [`Layout::SET_CBV`] |
//! | ... as a raw or structured buffer SRV | `STORAGE_BUFFER` array, set 6 | [`Layout::SET_SRV_RAW`] |
//! | ... as a raw or structured buffer UAV | `STORAGE_BUFFER` array, set 7 | [`Layout::SET_UAV_RAW`] |
//! | immediate samplers `s<n>, space 0` | embedded immutable samplers, binding `n` of set 8 | [`Layout::SET_IMMEDIATE_SAMPLERS`] |
//! | `t255`, `t254`, `u253` (space 1) | `STORAGE_BUFFER`, set 9, bindings 0, 1, 2 | [`Layout::SET_SYSTEM`] |
//! | root view `b|t|u<i>`, space 1, `i` < [`Layout::ROOT_VIEW_SLOTS`] | buffer device address read from push constant words `2i`, `2i+1` | [`Layout::PUSH_ROOT_VIEW_BYTE_OFFSET`] |
//! | user data `b0, space 0` | push constant words, one block of [`Layout::USER_DATA_WORDS`] per stage group; a compute shader gets both blocks, [`Layout::COMPUTE_USER_DATA_WORDS`] words | [`Layout::user_data_word_offset`], [`Layout::user_data_words`] |
//!
//! A heap slot `i` is element `i` of every one of sets 0 to 7 that its shader reads. One resource heap is
//! therefore one memory region that eight descriptor-set layouts alias. With `VK_EXT_descriptor_buffer`
//! the renderer binds the same buffer offset for each of these sets (`vkCmdSetDescriptorBufferOffsetsEXT`)
//! and makes every layout's binding `VK_DESCRIPTOR_TYPE_MUTABLE_EXT` over the types the set may hold, so
//! that the array stride is the same for all of them (the largest of the types listed). With plain
//! update-after-bind sets the same numbers apply, but a slot must then be written to every set whose type
//! it can be read as.
//!
//! The SPIR-V does not change between those two ways, so the renderer can start with either.
//!
//! # Why this and not something else
//!
//! - **One set per descriptor type** because Vulkan allows one descriptor type per binding and dxil-spirv
//!   declares one variable type per remapped access. This is the scheme of vkd3d-proton
//!   (`libs/vkd3d-shader/dxil.c`, `dxil_remap_inner`) and of dxil-spirv's own `--bindless` mode, so it is
//!   the path that upstream tests.
//! - **Raw and structured buffers as `STORAGE_BUFFER`** (`DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO`), not texel
//!   buffers: the translator reads and writes them as dwords and the console base address has no alignment
//!   promise beyond 4 bytes. Typed buffers (`buffer_load_format_*`) stay texel buffers.
//! - **Root views through buffer device address** because they are bare 64-bit addresses on the console
//!   side and cost no descriptor. `bufferDeviceAddress` is true on the target driver (`04-native-renderer-mechanics.md`,
//!   section 5).
//! - **Eight root view slots and 24 user data words per stage group** because that is what the 1,667 shader dump
//!   needs (`crates/tessera-shaders/examples/coverage.rs`): the highest root view slot read is 3, and the
//!   most user data words read are 20 (compute and vertex), 16 (mesh) and 16 (pixel). One dump of one run is
//!   a sample, not a bound; a larger index fails the conversion with a message.
//! - **A compute shader gets 48 words, the whole user data area.** A compute pipeline has no pixel stage, so
//!   the pixel group's 24 words are free. The 19,104 containers of the third real trace declare at most 42
//!   words in compute (read: 44, in groups of four) and at most 18 in vertex, mesh and pixel
//!   (`docs/research/09-constant-budget.md`). No bytes were added to the push constant block.
//! - **User data in push constants** because on the console it arrives in scalar registers, and push constants
//!   are scalar registers on AMD. The cost is the 256-byte limit (`maxPushConstantsSize` on RADV here):
//!   [`Layout::PUSH_CONSTANT_BYTES`] is spent in full.
//! - **Reserved views as storage buffers in a set of their own** because they are the same for every draw
//!   of a frame: bind once, no push constant space.
//! - **Stage inputs and outputs: dxil-spirv's defaults.** Locations come from the signature rows. Not
//!   tested for vertex-pixel pairs beyond what the harness runs (see the tests).
//!
//! # What it costs
//!
//! - Ten set layouts and ten bound sets per draw (`maxBoundDescriptorSets` is 32 on the target driver).
//! - Each heap array is [`Layout::HEAP_DESCRIPTORS`] long. Seven mutable arrays of 1,048,576 are 7,340,032
//!   descriptors in one pipeline layout, against `maxPerStageUpdateAfterBindResources` of 8,388,606
//!   (`04-native-renderer-mechanics.md` section 5). Whether the driver counts a mutable binding once or once per
//!   type of its list was not looked up; the layout was created and used on RADV (see Tested).
//! - Descriptor size is that of the largest type in each mutable list: the layout of `tests/gpu.rs` reports a
//!   64-byte stride on RADV (a sampled image is 64 bytes, a storage buffer 16). One console heap slot of 32 bytes
//!   therefore takes 64 bytes on the host. The heap slot index is the console byte offset divided by 32.
//! - The user data of a shader must fit [`Layout::user_data_words`] words (24, or 48 for compute) and a root
//!   view index must be below [`Layout::ROOT_VIEW_SLOTS`]; a shader outside that fails to convert with a message.
//! - The push constant block is the whole 256 bytes. Nothing else may use push constants.
//! - Pipeline layouts differ in set 8 (embedded immutable samplers): one layout per number of immediate samplers
//!   a shader reads. Every other part is shared.
//!
//! # Tested (measured, `tests/gpu.rs`, `tests/backend.rs`, RADV, Mesa 26.2.5)
//!
//! - The ten set layouts and the pipeline layout create, with 1,048,576-slot mutable heaps.
//! - Compute shaders from hand-assembled GFX10 code, translated by the vendored translator and converted here,
//!   write the expected values through a raw UAV found at heap slots 0, 1, 37, 4096, 700,000 and 1,048,575
//!   (set 7, mutable binding of a descriptor buffer), with user data in push constants. A shader told the wrong
//!   slot writes nothing.
//! - A vertex shader and a pixel shader from hand-assembled code draw a full-screen triangle; the pixel shader
//!   reads its colour from user data in the pixel group of the push constants; every pixel has the expected value.
//! - 1,667 of 1,667 dumped shaders convert, validate with `spirv-val --target-env vulkan1.3 --scalar-block-layout`,
//!   and the driver creates a pipeline from each of the 1,663 compute, vertex, pixel and mesh ones.
//!
//! # Not tested
//!
//! - Immutable samplers (set 8), the system set (set 9) and root views through buffer device address: only the
//!   numbers [`Layout::map`] gives them are checked, and that the converted modules with them are accepted. No
//!   shader that reads them ran.
//! - Heap sets 0 to 6 were created and bound but no shader read them at run time; set 7 was the only one read.
//!   That several sets alias one memory region with different descriptor types was not exercised.
//! - Vertex to pixel interface matching: the two shaders of the draw test share no varyings. The dump's pixel
//!   shaders were paired with a constant vertex shader, so their inputs were not matched either.
//! - `VK_EXT_descriptor_buffer` is what the tests use. Plain update-after-bind sets with the same numbers were
//!   not tried.

/// What kind of resource a DXIL access names (`dxil_spv_resource_kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A texture of any dimension, array or multisampled form.
    Texture,
    /// A typed buffer (`Buffer<T>`).
    TypedBuffer,
    /// A `ByteAddressBuffer`.
    RawBuffer,
    /// A `StructuredBuffer`.
    StructuredBuffer,
    /// A constant buffer.
    ConstantBuffer,
    /// A sampler.
    Sampler,
    /// Anything else (acceleration structures, feedback textures, ...).
    Other,
}

impl Kind {
    /// From the numeric `dxil_spv_resource_kind`.
    pub fn from_raw(raw: i32) -> Kind {
        match raw {
            1..=9 | 17 | 18 => Kind::Texture,
            10 | 15 => Kind::TypedBuffer,
            11 => Kind::RawBuffer,
            12 => Kind::StructuredBuffer,
            13 => Kind::ConstantBuffer,
            14 => Kind::Sampler,
            _ => Kind::Other,
        }
    }
}

/// The register class of an access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// `t` registers.
    Srv,
    /// `u` registers.
    Uav,
    /// `b` registers.
    Cbv,
    /// `s` registers.
    Sampler,
}

/// The shader stage that makes the access (`dxil_spv_shader_stage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Vertex.
    Vertex,
    /// Pixel.
    Pixel,
    /// Compute.
    Compute,
    /// Mesh.
    Mesh,
    /// Geometry (the generated rectangle shader).
    Geometry,
    /// Other stages, which the translator does not emit.
    Other,
}

impl Stage {
    /// From the numeric `dxil_spv_shader_stage`.
    pub fn from_raw(raw: i32) -> Stage {
        match raw {
            1 => Stage::Vertex,
            4 => Stage::Geometry,
            5 => Stage::Pixel,
            6 => Stage::Compute,
            14 => Stage::Mesh,
            _ => Stage::Other,
        }
    }
}

/// One access as dxil-spirv reports it (`dxil_spv_d3d_binding`), in our terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D3dBinding {
    /// The register class.
    pub class: Class,
    /// The stage that reads it.
    pub stage: Stage,
    /// The resource kind.
    pub kind: Kind,
    /// `register_space`.
    pub space: u32,
    /// `register_index`.
    pub index: u32,
    /// `range_size`.
    pub range: u32,
}

impl D3dBinding {
    /// True for an access through `ResourceDescriptorHeap[]` or `SamplerDescriptorHeap[]`: dxil-spirv marks
    /// it with all three of space, index and range set to `u32::MAX`.
    pub fn is_heap(&self) -> bool {
        self.space == u32::MAX && self.index == u32::MAX && self.range == u32::MAX
    }
}

/// How a binding is declared (`dxil_spv_vulkan_descriptor_type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Declared {
    /// The type the kind implies (textures, typed buffers, CBVs, samplers).
    Identity,
    /// A storage buffer.
    StorageBuffer,
    /// A pointer read from push constants.
    BufferDeviceAddress,
}

/// Where a mapped access lives in Vulkan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// An element of a descriptor array: `use_heap` in dxil-spirv terms.
    Heap {
        /// Descriptor set.
        set: u32,
        /// Binding in the set.
        binding: u32,
        /// Declared type.
        declared: Declared,
    },
    /// A plain binding, not indexed by the shader.
    Fixed {
        /// Descriptor set.
        set: u32,
        /// Binding in the set.
        binding: u32,
        /// Declared type.
        declared: Declared,
    },
    /// A buffer address in push constant words `2 * slot` and `2 * slot + 1`.
    RootView {
        /// The slot (equal to the title's root parameter index).
        slot: u32,
    },
    /// A block of the push constants, `offset_words` after the root view addresses.
    PushConstants {
        /// Word offset after the root view addresses.
        offset_words: u32,
    },
}

/// Why an access has no place in the layout.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Unmapped(pub String);

/// tessera's layout constants and the mapping function.
#[derive(Clone, Copy, Debug)]
pub struct Layout;

impl Layout {
    /// Bumped with any change of the numbers or rules here; part of every SPIR-V cache key.
    pub const VERSION: u32 = 1;

    /// Sampled images (SRV textures).
    pub const SET_SRV_TEXTURE: u32 = 0;
    /// Uniform texel buffers (typed buffer SRVs).
    pub const SET_SRV_TYPED: u32 = 1;
    /// Samplers of the sampler heap.
    pub const SET_SAMPLER: u32 = 2;
    /// Storage images (UAV textures).
    pub const SET_UAV_TEXTURE: u32 = 3;
    /// Storage texel buffers (typed buffer UAVs).
    pub const SET_UAV_TYPED: u32 = 4;
    /// Uniform buffers (CBVs read through the heap).
    pub const SET_CBV: u32 = 5;
    /// Storage buffers read as SRVs (raw and structured).
    pub const SET_SRV_RAW: u32 = 6;
    /// Storage buffers read or written as UAVs (raw and structured).
    pub const SET_UAV_RAW: u32 = 7;
    /// Embedded immutable samplers `s<n>`: binding `n`.
    pub const SET_IMMEDIATE_SAMPLERS: u32 = 8;
    /// The reserved views: binding 0 is `t255`, 1 is `t254`, 2 is `u253`.
    pub const SET_SYSTEM: u32 = 9;
    /// How many sets a pipeline layout has.
    pub const SET_COUNT: u32 = 10;
    /// The binding of the array in each of the heap sets 0 to 7.
    pub const HEAP_BINDING: u32 = 0;
    /// Length of every resource heap array (the D3D12 tier 2 limit).
    pub const HEAP_DESCRIPTORS: u32 = 1 << 20;
    /// Length of the sampler array. // shortcut: a guess; the console heap size is not measured.
    pub const SAMPLER_DESCRIPTORS: u32 = 4096;

    /// `t255`: the per-slot stride table and view addresses.
    pub const RESERVED_SRV_STRIDES: u32 = 255;
    /// `t254`: the title memory directory.
    pub const RESERVED_SRV_MEMORY: u32 = 254;
    /// `u253`: the fault list.
    pub const RESERVED_UAV_FAULTS: u32 = 253;
    /// The register space of root views and reserved views.
    pub const ROOT_VIEW_SPACE: u32 = 1;
    /// The register space of user data and immediate samplers.
    pub const USER_DATA_SPACE: u32 = 0;

    /// Root view slots in the push constants (title root parameter indices 0 to this minus 1).
    pub const ROOT_VIEW_SLOTS: u32 = 8;
    /// Words of user data per stage group.
    pub const USER_DATA_WORDS: u32 = 24;
    /// Words of user data a compute shader may read: its own group's block and the pixel group's block,
    /// which a compute pipeline does not use (the two blocks are adjacent in the push constants).
    pub const COMPUTE_USER_DATA_WORDS: u32 = Self::USER_DATA_GROUPS * Self::USER_DATA_WORDS;
    /// Stage groups with user data: vertex, mesh and compute share group 0, pixel is group 1.
    pub const USER_DATA_GROUPS: u32 = 2;
    /// Byte offset of the root view addresses in the push constants.
    pub const PUSH_ROOT_VIEW_BYTE_OFFSET: u32 = 0;
    /// Byte offset of the first user data block.
    pub const PUSH_USER_DATA_BYTE_OFFSET: u32 = Self::ROOT_VIEW_SLOTS * 8;
    /// Size of the whole push constant block in bytes; equals the `maxPushConstantsSize` of the target.
    pub const PUSH_CONSTANT_BYTES: u32 =
        Self::PUSH_USER_DATA_BYTE_OFFSET + Self::USER_DATA_GROUPS * Self::USER_DATA_WORDS * 4;
    /// Number of user data words in all groups (what dxil-spirv calls the root constant word count).
    pub const PUSH_USER_DATA_WORDS: u32 = Self::USER_DATA_GROUPS * Self::USER_DATA_WORDS;

    /// The word offset of the user data block of `stage`, counted after the root view addresses.
    pub fn user_data_word_offset(stage: Stage) -> u32 {
        match stage {
            Stage::Pixel => Self::USER_DATA_WORDS,
            _ => 0,
        }
    }

    /// How many user data words a shader of `stage` may read: [`Layout::USER_DATA_WORDS`], or
    /// [`Layout::COMPUTE_USER_DATA_WORDS`] for compute. The words start at [`Layout::user_data_word_offset`].
    pub fn user_data_words(stage: Stage) -> u32 {
        match stage {
            Stage::Compute => Self::COMPUTE_USER_DATA_WORDS,
            _ => Self::USER_DATA_WORDS,
        }
    }

    /// Where `b` goes in Vulkan, or why it has no place.
    pub fn map(b: &D3dBinding) -> Result<Place, Unmapped> {
        let no = |why: &str| {
            Err(Unmapped(format!(
                "{:?} {:?} space {} index {}: {why}",
                b.class, b.kind, b.space, b.index
            )))
        };
        if b.is_heap() {
            return Self::map_heap(b);
        }
        match (b.class, b.space) {
            (Class::Cbv, Self::USER_DATA_SPACE) if b.index == 0 => Ok(Place::PushConstants {
                offset_words: Self::user_data_word_offset(b.stage),
            }),
            (Class::Sampler, Self::USER_DATA_SPACE) => Ok(Place::Fixed {
                set: Self::SET_IMMEDIATE_SAMPLERS,
                binding: b.index,
                declared: Declared::Identity,
            }),
            (Class::Srv, Self::ROOT_VIEW_SPACE) if b.index == Self::RESERVED_SRV_STRIDES => {
                Ok(Self::system(0))
            }
            (Class::Srv, Self::ROOT_VIEW_SPACE) if b.index == Self::RESERVED_SRV_MEMORY => {
                Ok(Self::system(1))
            }
            (Class::Uav, Self::ROOT_VIEW_SPACE) if b.index == Self::RESERVED_UAV_FAULTS => {
                Ok(Self::system(2))
            }
            (Class::Cbv | Class::Srv | Class::Uav, Self::ROOT_VIEW_SPACE) => {
                if b.index < Self::ROOT_VIEW_SLOTS {
                    Ok(Place::RootView { slot: b.index })
                } else {
                    no("root view index is not below ROOT_VIEW_SLOTS")
                }
            }
            _ => no("the translator does not emit this register"),
        }
    }

    fn system(binding: u32) -> Place {
        Place::Fixed {
            set: Self::SET_SYSTEM,
            binding,
            declared: Declared::StorageBuffer,
        }
    }

    fn map_heap(b: &D3dBinding) -> Result<Place, Unmapped> {
        let heap = |set, declared| {
            Ok(Place::Heap {
                set,
                binding: Self::HEAP_BINDING,
                declared,
            })
        };
        let no = |why: &str| Err(Unmapped(format!("heap {:?} {:?}: {why}", b.class, b.kind)));
        match (b.class, b.kind) {
            (Class::Srv, Kind::Texture) => heap(Self::SET_SRV_TEXTURE, Declared::Identity),
            (Class::Srv, Kind::TypedBuffer) => heap(Self::SET_SRV_TYPED, Declared::Identity),
            (Class::Srv, Kind::RawBuffer | Kind::StructuredBuffer) => {
                heap(Self::SET_SRV_RAW, Declared::StorageBuffer)
            }
            (Class::Uav, Kind::Texture) => heap(Self::SET_UAV_TEXTURE, Declared::Identity),
            (Class::Uav, Kind::TypedBuffer) => heap(Self::SET_UAV_TYPED, Declared::Identity),
            (Class::Uav, Kind::RawBuffer | Kind::StructuredBuffer) => {
                heap(Self::SET_UAV_RAW, Declared::StorageBuffer)
            }
            (Class::Cbv, _) => heap(Self::SET_CBV, Declared::Identity),
            (Class::Sampler, _) => heap(Self::SET_SAMPLER, Declared::Identity),
            _ => no("no set for this kind"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(class: Class, stage: Stage, kind: Kind, space: u32, index: u32) -> D3dBinding {
        D3dBinding {
            class,
            stage,
            kind,
            space,
            index,
            range: 1,
        }
    }

    fn heap(class: Class, kind: Kind) -> D3dBinding {
        D3dBinding {
            class,
            stage: Stage::Compute,
            kind,
            space: u32::MAX,
            index: u32::MAX,
            range: u32::MAX,
        }
    }

    #[test]
    fn push_constants_fit_the_target_limit() {
        assert_eq!(Layout::PUSH_CONSTANT_BYTES, 256);
    }

    #[test]
    fn heap_sets_are_distinct_per_type() {
        let sets: Vec<u32> = [
            (Class::Srv, Kind::Texture),
            (Class::Srv, Kind::TypedBuffer),
            (Class::Sampler, Kind::Sampler),
            (Class::Uav, Kind::Texture),
            (Class::Uav, Kind::TypedBuffer),
            (Class::Cbv, Kind::ConstantBuffer),
            (Class::Srv, Kind::RawBuffer),
            (Class::Uav, Kind::RawBuffer),
        ]
        .iter()
        .map(|&(c, k)| match Layout::map(&heap(c, k)).unwrap() {
            Place::Heap { set, .. } => set,
            other => panic!("{other:?}"),
        })
        .collect();
        assert_eq!(sets, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn reserved_views_get_the_system_set() {
        let t255 = b(Class::Srv, Stage::Pixel, Kind::RawBuffer, 1, 255);
        let t254 = b(Class::Srv, Stage::Pixel, Kind::RawBuffer, 1, 254);
        let u253 = b(Class::Uav, Stage::Pixel, Kind::RawBuffer, 1, 253);
        for (x, binding) in [(t255, 0), (t254, 1), (u253, 2)] {
            assert_eq!(
                Layout::map(&x).unwrap(),
                Place::Fixed {
                    set: Layout::SET_SYSTEM,
                    binding,
                    declared: Declared::StorageBuffer
                }
            );
        }
    }

    #[test]
    fn root_views_and_user_data() {
        let v = b(Class::Srv, Stage::Vertex, Kind::RawBuffer, 1, 3);
        assert_eq!(Layout::map(&v).unwrap(), Place::RootView { slot: 3 });
        let far = b(Class::Srv, Stage::Vertex, Kind::RawBuffer, 1, 8);
        assert!(Layout::map(&far).is_err());
        let ud = |s| b(Class::Cbv, s, Kind::ConstantBuffer, 0, 0);
        assert_eq!(
            Layout::map(&ud(Stage::Pixel)).unwrap(),
            Place::PushConstants { offset_words: 24 }
        );
        assert_eq!(
            Layout::map(&ud(Stage::Vertex)).unwrap(),
            Place::PushConstants { offset_words: 0 }
        );
    }

    #[test]
    fn compute_gets_both_blocks_and_nobody_else_does() {
        assert_eq!(Layout::user_data_words(Stage::Compute), 48);
        for s in [Stage::Vertex, Stage::Pixel, Stage::Mesh, Stage::Geometry] {
            assert_eq!(Layout::user_data_words(s), 24);
        }
        // Compute starts at word 0 of the user data area and ends where the area ends.
        assert_eq!(Layout::user_data_word_offset(Stage::Compute), 0);
        assert_eq!(Layout::user_data_words(Stage::Compute), Layout::PUSH_USER_DATA_WORDS);
        assert_eq!(
            (Layout::PUSH_USER_DATA_BYTE_OFFSET / 4 + Layout::user_data_words(Stage::Compute)) * 4,
            Layout::PUSH_CONSTANT_BYTES
        );
    }

    #[test]
    fn immediate_samplers() {
        let s = b(Class::Sampler, Stage::Pixel, Kind::Sampler, 0, 2);
        assert_eq!(
            Layout::map(&s).unwrap(),
            Place::Fixed {
                set: 8,
                binding: 2,
                declared: Declared::Identity
            }
        );
    }
}
