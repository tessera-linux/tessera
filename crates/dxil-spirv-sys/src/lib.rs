//! Raw declarations for the C API of dxil-spirv (`dxil_spirv_c.h`, MIT licensed upstream).
//!
//! Only what tessera calls is declared, written by hand from the header of dxil-spirv 2.79.0. Layouts
//! match the C structs on x86-64 Linux (`unsigned` is `u32`, enums are `i32`, `dxil_spv_bool` is `u8`).
//! The safe wrapper lives in `tessera-shaders`.
//!
//! The library is built outside the repository; `build.rs` finds it (see `README.md`).

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_int, c_void};

/// The git commit of the dxil-spirv checkout the library was built from (`unknown` when the build directory
/// is not inside a checkout). Only present with feature `link`.
#[cfg(feature = "link")]
pub const COMMIT: &str = env!("DXIL_SPIRV_COMMIT");

pub type dxil_spv_bool = u8;
pub const DXIL_SPV_TRUE: dxil_spv_bool = 1;
pub const DXIL_SPV_FALSE: dxil_spv_bool = 0;

pub type dxil_spv_result = c_int;
pub const DXIL_SPV_SUCCESS: dxil_spv_result = 0;
pub const DXIL_SPV_ERROR_OUT_OF_MEMORY: dxil_spv_result = -1;
pub const DXIL_SPV_ERROR_GENERIC: dxil_spv_result = -2;
pub const DXIL_SPV_ERROR_UNSUPPORTED_FEATURE: dxil_spv_result = -3;
pub const DXIL_SPV_ERROR_PARSER: dxil_spv_result = -4;
pub const DXIL_SPV_ERROR_FAILED_VALIDATION: dxil_spv_result = -5;
pub const DXIL_SPV_ERROR_INVALID_ARGUMENT: dxil_spv_result = -6;
pub const DXIL_SPV_ERROR_NO_DATA: dxil_spv_result = -7;

pub type dxil_spv_shader_stage = c_int;
pub const DXIL_SPV_STAGE_UNKNOWN: dxil_spv_shader_stage = 0;
pub const DXIL_SPV_STAGE_VERTEX: dxil_spv_shader_stage = 1;
pub const DXIL_SPV_STAGE_HULL: dxil_spv_shader_stage = 2;
pub const DXIL_SPV_STAGE_DOMAIN: dxil_spv_shader_stage = 3;
pub const DXIL_SPV_STAGE_GEOMETRY: dxil_spv_shader_stage = 4;
pub const DXIL_SPV_STAGE_PIXEL: dxil_spv_shader_stage = 5;
pub const DXIL_SPV_STAGE_COMPUTE: dxil_spv_shader_stage = 6;
pub const DXIL_SPV_STAGE_AMPLIFICATION: dxil_spv_shader_stage = 13;
pub const DXIL_SPV_STAGE_MESH: dxil_spv_shader_stage = 14;

pub type dxil_spv_resource_kind = c_int;
pub const DXIL_SPV_RESOURCE_KIND_INVALID: dxil_spv_resource_kind = 0;
pub const DXIL_SPV_RESOURCE_KIND_TEXTURE_1D: dxil_spv_resource_kind = 1;
pub const DXIL_SPV_RESOURCE_KIND_TEXTURE_2D: dxil_spv_resource_kind = 2;
pub const DXIL_SPV_RESOURCE_KIND_TEXTURE_2DMS: dxil_spv_resource_kind = 3;
pub const DXIL_SPV_RESOURCE_KIND_TEXTURE_3D: dxil_spv_resource_kind = 4;
pub const DXIL_SPV_RESOURCE_KIND_TEXTURE_CUBE: dxil_spv_resource_kind = 5;
pub const DXIL_SPV_RESOURCE_KIND_TEXTURE_1D_ARRAY: dxil_spv_resource_kind = 6;
pub const DXIL_SPV_RESOURCE_KIND_TEXTURE_2D_ARRAY: dxil_spv_resource_kind = 7;
pub const DXIL_SPV_RESOURCE_KIND_TEXTURE_2D_MS_ARRAY: dxil_spv_resource_kind = 8;
pub const DXIL_SPV_RESOURCE_KIND_TEXTURE_CUBE_ARRAY: dxil_spv_resource_kind = 9;
pub const DXIL_SPV_RESOURCE_KIND_TYPED_BUFFER: dxil_spv_resource_kind = 10;
pub const DXIL_SPV_RESOURCE_KIND_RAW_BUFFER: dxil_spv_resource_kind = 11;
pub const DXIL_SPV_RESOURCE_KIND_STRUCTURED_BUFFER: dxil_spv_resource_kind = 12;
pub const DXIL_SPV_RESOURCE_KIND_CONSTANT_BUFFER: dxil_spv_resource_kind = 13;
pub const DXIL_SPV_RESOURCE_KIND_SAMPLER: dxil_spv_resource_kind = 14;
pub const DXIL_SPV_RESOURCE_KIND_TBUFFER: dxil_spv_resource_kind = 15;
pub const DXIL_SPV_RESOURCE_KIND_RT_ACCELERATION_STRUCTURE: dxil_spv_resource_kind = 16;

pub type dxil_spv_vulkan_descriptor_type = c_int;
pub const DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_IDENTITY: dxil_spv_vulkan_descriptor_type = 0;
pub const DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO: dxil_spv_vulkan_descriptor_type = 1;
pub const DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_TEXEL_BUFFER: dxil_spv_vulkan_descriptor_type = 2;
pub const DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_BUFFER_DEVICE_ADDRESS: dxil_spv_vulkan_descriptor_type = 3;
pub const DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_UBO: dxil_spv_vulkan_descriptor_type = 4;
pub const DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_INPUT_ATTACHMENT: dxil_spv_vulkan_descriptor_type = 5;
pub const DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO_SCALAR_ALIGNED: dxil_spv_vulkan_descriptor_type = 6;

pub type dxil_spv_meta_descriptor = c_int;
pub const DXIL_SPV_META_DESCRIPTOR_RESOURCE_DESCRIPTOR_HEAP_SIZE: dxil_spv_meta_descriptor = 0;
pub const DXIL_SPV_META_DESCRIPTOR_RAW_DESCRIPTOR_HEAP_VIEW: dxil_spv_meta_descriptor = 1;

pub type dxil_spv_meta_descriptor_kind = c_int;
pub const DXIL_SPV_META_DESCRIPTOR_KIND_PUSH_CONSTANT: dxil_spv_meta_descriptor_kind = 1;
pub const DXIL_SPV_META_DESCRIPTOR_KIND_PUSH_BDA: dxil_spv_meta_descriptor_kind = 2;
pub const DXIL_SPV_META_DESCRIPTOR_KIND_UBO_CONTAINING_CONSTANT: dxil_spv_meta_descriptor_kind = 3;
pub const DXIL_SPV_META_DESCRIPTOR_KIND_UBO_CONTAINING_BDA: dxil_spv_meta_descriptor_kind = 4;
pub const DXIL_SPV_META_DESCRIPTOR_KIND_READONLY_SSBO: dxil_spv_meta_descriptor_kind = 5;

pub type dxil_spv_shader_quirk = c_int;
pub type dxil_spv_log_level = c_int;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct dxil_spv_d3d_binding {
    pub stage: dxil_spv_shader_stage,
    pub kind: dxil_spv_resource_kind,
    pub resource_index: u32,
    pub register_space: u32,
    pub register_index: u32,
    pub range_size: u32,
    pub alignment: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct dxil_spv_bindless {
    pub heap_root_offset: u32,
    pub use_heap: dxil_spv_bool,
}

/// `root_constant_index` and `input_attachment_index` share one union in C; both are `unsigned`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct dxil_spv_vulkan_binding {
    pub set: u32,
    pub binding: u32,
    pub root_constant_index: u32,
    pub bindless: dxil_spv_bindless,
    pub descriptor_type: dxil_spv_vulkan_descriptor_type,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct dxil_spv_uav_d3d_binding {
    pub d3d_binding: dxil_spv_d3d_binding,
    pub has_counter: dxil_spv_bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct dxil_spv_srv_vulkan_binding {
    pub buffer_binding: dxil_spv_vulkan_binding,
    pub offset_binding: dxil_spv_vulkan_binding,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct dxil_spv_uav_vulkan_binding {
    pub buffer_binding: dxil_spv_vulkan_binding,
    pub counter_binding: dxil_spv_vulkan_binding,
    pub offset_binding: dxil_spv_vulkan_binding,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union dxil_spv_cbv_vulkan_union {
    pub uniform_binding: dxil_spv_vulkan_binding,
    /// `dxil_spv_push_constant_mapping`: the offset of the first word of the block in the push constants.
    pub offset_in_words: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct dxil_spv_cbv_vulkan_binding {
    pub vulkan: dxil_spv_cbv_vulkan_union,
    pub push_constant: dxil_spv_bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct dxil_spv_d3d_vertex_input {
    pub semantic: *const c_char,
    pub semantic_index: u32,
    pub start_row: u32,
    pub rows: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct dxil_spv_vulkan_vertex_input {
    pub location: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct dxil_spv_d3d_shader_stage_io {
    pub semantic: *const c_char,
    pub semantic_index: u32,
    pub start_row: u32,
    pub rows: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct dxil_spv_vulkan_shader_stage_io {
    pub location: u32,
    pub component: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct dxil_spv_compiled_spirv {
    pub data: *const c_void,
    pub size: usize,
}

pub type dxil_spv_srv_remapper_cb = unsafe extern "C" fn(
    userdata: *mut c_void,
    d3d: *const dxil_spv_d3d_binding,
    vk: *mut dxil_spv_srv_vulkan_binding,
) -> dxil_spv_bool;
pub type dxil_spv_sampler_remapper_cb = unsafe extern "C" fn(
    userdata: *mut c_void,
    d3d: *const dxil_spv_d3d_binding,
    vk: *mut dxil_spv_vulkan_binding,
) -> dxil_spv_bool;
pub type dxil_spv_uav_remapper_cb = unsafe extern "C" fn(
    userdata: *mut c_void,
    d3d: *const dxil_spv_uav_d3d_binding,
    vk: *mut dxil_spv_uav_vulkan_binding,
) -> dxil_spv_bool;
pub type dxil_spv_cbv_remapper_cb = unsafe extern "C" fn(
    userdata: *mut c_void,
    d3d: *const dxil_spv_d3d_binding,
    vk: *mut dxil_spv_cbv_vulkan_binding,
) -> dxil_spv_bool;
pub type dxil_spv_vertex_input_remapper_cb = unsafe extern "C" fn(
    userdata: *mut c_void,
    d3d: *const dxil_spv_d3d_vertex_input,
    vk: *mut dxil_spv_vulkan_vertex_input,
) -> dxil_spv_bool;
pub type dxil_spv_shader_stage_io_remapper_cb = unsafe extern "C" fn(
    userdata: *mut c_void,
    d3d: *const dxil_spv_d3d_shader_stage_io,
    vk: *mut dxil_spv_vulkan_shader_stage_io,
) -> dxil_spv_bool;
pub type dxil_spv_log_cb =
    unsafe extern "C" fn(userdata: *mut c_void, level: dxil_spv_log_level, msg: *const c_char);

/// Option identifiers (`dxil_spv_option`).
pub mod option {
    pub const SHADER_DEMOTE_TO_HELPER: i32 = 1;
    pub const ROOT_CONSTANT_INLINE_UNIFORM_BLOCK: i32 = 5;
    pub const BINDLESS_CBV_SSBO_EMULATION: i32 = 6;
    pub const PHYSICAL_STORAGE_BUFFER: i32 = 7;
    pub const SSBO_ALIGNMENT: i32 = 9;
    pub const TYPED_UAV_READ_WITHOUT_FORMAT: i32 = 10;
    pub const BINDLESS_TYPED_BUFFER_OFFSETS: i32 = 12;
    pub const STORAGE_INPUT_OUTPUT_16BIT: i32 = 14;
    pub const MIN_PRECISION_NATIVE_16BIT: i32 = 16;
    pub const SCALAR_BLOCK_LAYOUT: i32 = 20;
    pub const BARYCENTRIC_KHR: i32 = 21;
    pub const DENORM_PRESERVE_SUPPORT: i32 = 26;
    pub const SUBGROUP_PROPERTIES: i32 = 34;
    pub const DESCRIPTOR_HEAP_ROBUSTNESS: i32 = 35;
    pub const COMPUTE_SHADER_DERIVATIVES: i32 = 40;
    pub const VULKAN_MEMORY_MODEL: i32 = 45;
}

/// An option that is a type tag and one boolean.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OptionBool {
    pub ty: i32,
    pub value: dxil_spv_bool,
}

/// An option that is a type tag and one `unsigned`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OptionU32 {
    pub ty: i32,
    pub value: u32,
}

/// An option that is a type tag and two booleans (scalar block layout, denorm preserve, compute derivatives).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OptionBool2 {
    pub ty: i32,
    pub a: dxil_spv_bool,
    pub b: dxil_spv_bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OptionRootConstantInlineUniformBlock {
    pub ty: i32,
    pub desc_set: u32,
    pub binding: u32,
    pub enable: dxil_spv_bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OptionSubgroupProperties {
    pub ty: i32,
    pub minimum_size: u32,
    pub maximum_size: u32,
}

#[repr(C)]
pub struct dxil_spv_parsed_blob_s {
    _private: [u8; 0],
}
pub type dxil_spv_parsed_blob = *mut dxil_spv_parsed_blob_s;

#[repr(C)]
pub struct dxil_spv_converter_s {
    _private: [u8; 0],
}
pub type dxil_spv_converter = *mut dxil_spv_converter_s;

unsafe extern "C" {
    pub fn dxil_spv_get_version(major: *mut u32, minor: *mut u32, patch: *mut u32);

    pub fn dxil_spv_parse_dxil_blob(
        data: *const c_void,
        size: usize,
        blob: *mut dxil_spv_parsed_blob,
    ) -> dxil_spv_result;
    pub fn dxil_spv_parsed_blob_free(blob: dxil_spv_parsed_blob);
    pub fn dxil_spv_parsed_blob_get_disassembled_ir(
        blob: dxil_spv_parsed_blob,
        text: *mut *const c_char,
    ) -> dxil_spv_result;
    pub fn dxil_spv_parsed_blob_get_shader_stage(blob: dxil_spv_parsed_blob) -> dxil_spv_shader_stage;
    pub fn dxil_spv_parsed_blob_scan_resources(
        blob: dxil_spv_parsed_blob,
        srv: dxil_spv_srv_remapper_cb,
        sampler: dxil_spv_sampler_remapper_cb,
        cbv: dxil_spv_cbv_remapper_cb,
        uav: dxil_spv_uav_remapper_cb,
        userdata: *mut c_void,
    ) -> dxil_spv_result;

    pub fn dxil_spv_set_thread_log_callback(cb: Option<dxil_spv_log_cb>, userdata: *mut c_void);

    pub fn dxil_spv_create_converter(
        blob: dxil_spv_parsed_blob,
        converter: *mut dxil_spv_converter,
    ) -> dxil_spv_result;
    pub fn dxil_spv_converter_free(converter: dxil_spv_converter);
    pub fn dxil_spv_converter_set_stage_input_remapper(
        c: dxil_spv_converter,
        cb: dxil_spv_shader_stage_io_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_stage_output_remapper(
        c: dxil_spv_converter,
        cb: dxil_spv_shader_stage_io_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_vertex_input_remapper(
        c: dxil_spv_converter,
        cb: dxil_spv_vertex_input_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_srv_remapper(
        c: dxil_spv_converter,
        cb: dxil_spv_srv_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_sampler_remapper(
        c: dxil_spv_converter,
        cb: dxil_spv_sampler_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_uav_remapper(
        c: dxil_spv_converter,
        cb: dxil_spv_uav_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_cbv_remapper(
        c: dxil_spv_converter,
        cb: dxil_spv_cbv_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_root_constant_word_count(c: dxil_spv_converter, words: u32);
    pub fn dxil_spv_converter_set_root_descriptor_count(c: dxil_spv_converter, count: u32);
    pub fn dxil_spv_converter_run(c: dxil_spv_converter) -> dxil_spv_result;
    pub fn dxil_spv_converter_get_compiled_spirv(
        c: dxil_spv_converter,
        out: *mut dxil_spv_compiled_spirv,
    ) -> dxil_spv_result;
    pub fn dxil_spv_converter_get_compiled_entry_point(
        c: dxil_spv_converter,
        entry: *mut *const c_char,
    ) -> dxil_spv_result;
    pub fn dxil_spv_converter_supports_option(option: i32) -> dxil_spv_bool;
    /// `option` points at one of the `Option*` structs, whose first field is the type tag.
    pub fn dxil_spv_converter_add_option(
        c: dxil_spv_converter,
        option: *const c_void,
    ) -> dxil_spv_result;
    pub fn dxil_spv_converter_uses_subgroup_size(c: dxil_spv_converter) -> dxil_spv_bool;
    pub fn dxil_spv_converter_get_compute_workgroup_dimensions(
        c: dxil_spv_converter,
        x: *mut u32,
        y: *mut u32,
        z: *mut u32,
    ) -> dxil_spv_result;
    pub fn dxil_spv_converter_get_compute_required_wave_size(
        c: dxil_spv_converter,
        wave_size: *mut u32,
    ) -> dxil_spv_result;
    pub fn dxil_spv_converter_get_analysis_warnings(c: dxil_spv_converter) -> *const c_char;
    pub fn dxil_spv_converter_set_meta_descriptor(
        c: dxil_spv_converter,
        meta: dxil_spv_meta_descriptor,
        kind: dxil_spv_meta_descriptor_kind,
        desc_set: u32,
        binding_or_push_index: u32,
    ) -> dxil_spv_result;

    pub fn dxil_spv_begin_thread_allocator_context();
    pub fn dxil_spv_end_thread_allocator_context();
    pub fn dxil_spv_reset_thread_allocator_context();
}

#[cfg(all(test, feature = "link"))]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn struct_sizes_match_the_c_header() {
        // Computed by hand from dxil_spirv_c.h for x86-64 (4-byte int, 8-byte pointer).
        assert_eq!(size_of::<dxil_spv_d3d_binding>(), 28);
        assert_eq!(size_of::<dxil_spv_vulkan_binding>(), 24);
        assert_eq!(size_of::<dxil_spv_srv_vulkan_binding>(), 48);
        assert_eq!(size_of::<dxil_spv_uav_vulkan_binding>(), 72);
        assert_eq!(size_of::<dxil_spv_uav_d3d_binding>(), 32);
        assert_eq!(size_of::<dxil_spv_cbv_vulkan_binding>(), 28);
    }

    #[test]
    fn library_reports_a_version() {
        let (mut a, mut b, mut c) = (0, 0, 0);
        // SAFETY: the three pointers are valid for writes of one u32 each.
        unsafe { dxil_spv_get_version(&mut a, &mut b, &mut c) };
        assert_eq!(a, 2);
        assert!(b >= 79);
    }
}
