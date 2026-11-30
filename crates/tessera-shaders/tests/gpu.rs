//! Converted shaders running on the machine's GPU, offscreen.
//!
//! Needs `--features dxil-spirv` (and `DXIL_SPIRV_DIR` at build time) and a Vulkan device with
//! `VK_EXT_descriptor_buffer` and `VK_EXT_mutable_descriptor_type`. There is no validation layer on the
//! machine these were written on, so a pass means "the driver accepts it and the data is right".
#![cfg(feature = "dxil-spirv")]

mod common;

use common::programs;
use common::{Gpu, Heaps, HostBuffer, VkLayout};
use tessera_shaders::spirv::{DxilToSpirv, Spirv};
use tessera_shaders::{Dxil, DxilSpirv, Layout};
use victory_shader::emit::HostShader;
use victory_shader::native::RootType;

/// Builds the push constant block for a compute shader whose user data holds `inputs` in dwords 0..4 and
/// the heap byte offset of the UAV table in the dword its root parameter 1 names.
fn push_for(shader: &HostShader, inputs: [u32; 4], heap_slot: u32) -> Vec<u32> {
    assert!(shader.user_data_dwords() <= Layout::USER_DATA_WORDS);
    let mut words = vec![0u32; (Layout::PUSH_CONSTANT_BYTES / 4) as usize];
    let base = (Layout::PUSH_USER_DATA_BYTE_OFFSET / 4 + Layout::user_data_word_offset(layout_stage())) as usize;
    for u in &shader.user_data {
        words[base + u.index as usize] = match (u.root, u.slot) {
            (RootType::Constants, 0) => inputs[u.dword as usize],
            // The console descriptor size is 32 bytes: the table value is the byte offset of the slot.
            (RootType::Table, 1) => heap_slot * 32,
            other => panic!("unexpected user data {other:?}"),
        };
    }
    words
}

fn layout_stage() -> tessera_shaders::layout::Stage {
    tessera_shaders::layout::Stage::Compute
}

struct Rig {
    gpu: Gpu,
    layout: VkLayout,
    resource: HostBuffer,
    sampler: HostBuffer,
    system_offset: u64,
    out: HostBuffer,
}

fn rig() -> Rig {
    let gpu = Gpu::new().expect("a Vulkan device with descriptor buffer and mutable descriptors");
    let layout = gpu.layout(Layout::HEAP_DESCRIPTORS, 0).expect("layout");
    let system_offset = layout.heap_bytes.next_multiple_of(65536);
    let usage = ash::vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT | ash::vk::BufferUsageFlags::SAMPLER_DESCRIPTOR_BUFFER_EXT;
    let resource = gpu.host_buffer(system_offset + layout.system_bytes.next_multiple_of(4096), usage).expect("resource buffer");
    let sampler = gpu
        .host_buffer(layout.sampler_bytes.max(4096), ash::vk::BufferUsageFlags::SAMPLER_DESCRIPTOR_BUFFER_EXT)
        .expect("sampler buffer");
    let out = gpu.host_buffer(4096, ash::vk::BufferUsageFlags::STORAGE_BUFFER).expect("out buffer");
    Rig { gpu, layout, resource, sampler, system_offset, out }
}

fn convert(shader: &HostShader) -> Spirv {
    DxilSpirv.convert(&Dxil { shader: shader.clone() }).expect("conversion")
}

impl Rig {
    fn heaps(&self) -> Heaps<'_> {
        Heaps { resource: &self.resource, system_offset: self.system_offset, sampler: &self.sampler }
    }

    /// Puts a raw-buffer UAV descriptor of the output buffer at heap slot `slot`.
    fn bind_out_at(&mut self, slot: u32) {
        let size = self.gpu.db_props.storage_buffer_descriptor_size;
        let at = slot as usize * self.layout.stride as usize;
        let (address, range) = (self.out.address, self.out.size);
        let dst = &mut self.resource.bytes_mut()[at..at + size];
        self.gpu.storage_buffer_descriptor(address, range, dst);
    }

    fn run(&mut self, spirv: &Spirv, push: &[u32], groups: [u32; 3]) {
        let pipeline = self.gpu.compute_pipeline(&self.layout, spirv).expect("compute pipeline");
        self.out.bytes_mut().fill(0xEE);
        self.gpu
            .dispatch(&self.layout, pipeline, &self.heaps(), push, groups)
            .expect("dispatch");
        // SAFETY: the dispatch has completed (fence waited) and the pipeline is not used again.
        unsafe { self.gpu.device.destroy_pipeline(pipeline, None) };
    }

    fn out_words(&self, n: usize) -> Vec<u32> {
        self.out.bytes()[..4 * n].as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect()
    }
}

#[test]
fn mutable_heap_layout_sizes() {
    let rig = rig();
    eprintln!(
        "device {}: heap of {} slots is {} bytes, stride {} bytes; sampler set {} bytes; system set {} bytes; \
         descriptor sizes: storage buffer {}, sampled image {}, storage image {}, uniform buffer {}, sampler {}",
        rig.gpu.name,
        rig.layout.heap_count,
        rig.layout.heap_bytes,
        rig.layout.stride,
        rig.layout.sampler_bytes,
        rig.layout.system_bytes,
        rig.gpu.db_props.storage_buffer_descriptor_size,
        rig.gpu.db_props.sampled_image_descriptor_size,
        rig.gpu.db_props.storage_image_descriptor_size,
        rig.gpu.db_props.uniform_buffer_descriptor_size,
        rig.gpu.db_props.sampler_descriptor_size,
    );
    assert!(rig.layout.stride >= rig.gpu.db_props.sampled_image_descriptor_size as u64);
    assert_eq!(rig.layout.stride * rig.layout.heap_count as u64, rig.layout.heap_bytes);
}

#[test]
fn alu_compute_shader_writes_expected_values_through_the_heap() {
    let mut rig = rig();
    let shader = programs::alu_one_thread();
    let spirv = convert(&shader);
    assert_eq!(spirv.workgroup, Some([1, 1, 1]));
    // The UAV is read through the heap as a raw buffer of set 7 and nothing else.
    assert_eq!(spirv.usage.heap_sets, 1 << Layout::SET_UAV_RAW);
    let cases: [([u32; 4], u32); 3] = [
        ([7, 6, 100, 0], 7 * 6 + 100),
        ([0xFFFF_FFFF, 3, 5, 0xF0F0_F0F0], (0xFFFF_FFFFu32.wrapping_mul(3).wrapping_add(5)) ^ 0xF0F0_F0F0),
        ([1234, 5678, 9, 0x55AA], (1234u32 * 5678 + 9) ^ 0x55AA),
    ];
    // Heap slots across the array, including the last one.
    for slot in [0, 1, 37, 4096, 700_000, Layout::HEAP_DESCRIPTORS - 1] {
        rig.bind_out_at(slot);
        for (inputs, want) in cases {
            rig.run(&spirv, &push_for(&shader, inputs, slot), [1, 1, 1]);
            assert_eq!(rig.out_words(2), vec![want, 0xEEEE_EEEE], "slot {slot}, inputs {inputs:x?}");
        }
    }
}

#[test]
fn compute_shader_with_64_threads_stores_per_thread() {
    let mut rig = rig();
    let shader = programs::per_thread();
    let spirv = convert(&shader);
    assert_eq!(spirv.workgroup, Some([64, 1, 1]));
    rig.bind_out_at(5);
    rig.run(&spirv, &push_for(&shader, [3, 11, 0, 0], 5), [1, 1, 1]);
    let got = rig.out_words(65);
    let want: Vec<u32> = (0..64u32).map(|t| t * 3 + 11).chain([0xEEEE_EEEE]).collect();
    assert_eq!(got, want);
}

#[test]
fn a_wrong_heap_slot_writes_nowhere() {
    // The shader's slot selects the descriptor: with the descriptor at slot 9 and the shader told slot 10,
    // nothing reaches the buffer (the descriptor there is zero; RADV drops the write).
    let mut rig = rig();
    let shader = programs::alu_one_thread();
    let spirv = convert(&shader);
    rig.resource.bytes_mut()[..2048].fill(0);
    rig.bind_out_at(9);
    rig.run(&spirv, &push_for(&shader, [1, 2, 3, 4], 10), [1, 1, 1]);
    assert_eq!(rig.out_words(1), vec![0xEEEE_EEEE]);
}

#[test]
fn hand_assembled_programs_decode_to_the_intended_instructions() {
    use programs::mnemonics;
    let (_, vs) = programs::vs_fullscreen();
    assert_eq!(
        mnemonics(&vs),
        ["v_and_b32", "v_lshrrev_b32", "v_cvt_f32_u32", "v_cvt_f32_u32", "v_fma_f32", "v_fma_f32", "v_mov_b32", "v_mov_b32", "exp", "s_endpgm"]
    );
    let (_, ps) = programs::ps_constant_colour();
    assert_eq!(mnemonics(&ps), ["v_mov_b32", "v_mov_b32", "v_mov_b32", "v_mov_b32", "exp", "s_endpgm"]);
}

#[test]
fn vertex_and_pixel_shaders_draw_a_known_colour() {
    let rig = rig();
    let (vs_host, _) = programs::vs_fullscreen();
    let (ps_host, _) = programs::ps_constant_colour();
    let vs = convert(&vs_host);
    let ps = convert(&ps_host);
    let pipeline = rig.gpu.graphics_pipeline(&rig.layout, Some(&vs), Some(&ps), None).expect("graphics pipeline");
    // The pixel stage's user data are four floats; they sit in the pixel group of the push constants.
    let colour = [0.25f32, 0.5, 0.75, 1.0];
    let mut push = vec![0u32; (Layout::PUSH_CONSTANT_BYTES / 4) as usize];
    let base = (Layout::PUSH_USER_DATA_BYTE_OFFSET / 4 + Layout::user_data_word_offset(tessera_shaders::layout::Stage::Pixel)) as usize;
    for u in &ps_host.user_data {
        assert_eq!((u.root, u.slot), (RootType::Constants, 0));
        push[base + u.index as usize] = colour[u.dword as usize].to_bits();
    }
    let n = 64u32;
    let pixels = rig
        .gpu
        .draw(&rig.layout, pipeline, &rig.heaps(), &push, 3, n)
        .expect("draw");
    let wrong = pixels.as_chunks::<4>().0.iter().filter(|p| **p != colour).count();
    assert_eq!(wrong, 0, "of {} pixels; first pixel {:?}", n * n, &pixels[..4]);
}
