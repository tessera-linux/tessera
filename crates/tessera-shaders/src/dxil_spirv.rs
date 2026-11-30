//! The linked backend: dxil-spirv through its C API, with tessera's [`Layout`] in the remap callbacks.
//!
//! Needs feature `dxil-spirv` and the library built outside the tree (`crates/dxil-spirv-sys/README.md`).

use std::ffi::{CStr, c_void};

use dxil_spirv_sys as sys;

use crate::Dxil;
use crate::layout::{Class, D3dBinding, Declared, Kind, Layout, Place, Stage};
use crate::spirv::{DxilToSpirv, Spirv, SpirvError, Usage};

/// dxil-spirv through its C API.
#[derive(Clone, Copy, Debug, Default)]
pub struct DxilSpirv;

/// The version of the linked library, as `major.minor.patch`.
pub fn library_version() -> String {
    let (mut a, mut b, mut c) = (0u32, 0u32, 0u32);
    // SAFETY: the three pointers are valid for writes of one u32 each.
    unsafe { sys::dxil_spv_get_version(&mut a, &mut b, &mut c) };
    format!("{a}.{b}.{c}")
}

/// What the callbacks write to while one conversion runs.
#[derive(Default)]
struct State {
    usage: Usage,
    errors: Vec<String>,
    log: Vec<String>,
}

fn d3d(class: Class, d: &sys::dxil_spv_d3d_binding) -> D3dBinding {
    D3dBinding {
        class,
        stage: Stage::from_raw(d.stage),
        kind: Kind::from_raw(d.kind),
        space: d.register_space,
        index: d.register_index,
        range: d.range_size,
    }
}

fn declared(d: Declared) -> i32 {
    match d {
        Declared::Identity => sys::DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_IDENTITY,
        Declared::StorageBuffer => sys::DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO,
        Declared::BufferDeviceAddress => sys::DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_BUFFER_DEVICE_ADDRESS,
    }
}

/// Resolves one access; on failure records why and returns `None`.
fn place(st: &mut State, b: &D3dBinding) -> Option<Place> {
    match Layout::map(b) {
        Ok(p) => {
            st.usage.record(&p);
            Some(p)
        }
        Err(e) => {
            st.errors.push(e.0);
            None
        }
    }
}

fn fill(out: &mut sys::dxil_spv_vulkan_binding, p: Place) {
    *out = sys::dxil_spv_vulkan_binding::default();
    match p {
        Place::Heap {
            set,
            binding,
            declared: d,
        } => {
            out.set = set;
            out.binding = binding;
            out.bindless.use_heap = sys::DXIL_SPV_TRUE;
            out.root_constant_index = u32::MAX;
            out.descriptor_type = declared(d);
        }
        Place::Fixed {
            set,
            binding,
            declared: d,
        } => {
            out.set = set;
            out.binding = binding;
            out.descriptor_type = declared(d);
        }
        Place::RootView { slot } => {
            out.root_constant_index = slot;
            out.descriptor_type = declared(Declared::BufferDeviceAddress);
        }
        Place::PushConstants { .. } => unreachable!("push constants are CBV only"),
    }
}

/// # Safety
/// `ud` is the `State` of the running conversion; `d3d` and `out` are valid pointers from dxil-spirv.
unsafe extern "C" fn srv_cb(
    ud: *mut c_void,
    d: *const sys::dxil_spv_d3d_binding,
    out: *mut sys::dxil_spv_srv_vulkan_binding,
) -> u8 {
    // SAFETY: see the function's contract; the converter runs on this thread and does not alias them.
    let (st, d, out) = unsafe { (&mut *ud.cast::<State>(), &*d, &mut *out) };
    *out = sys::dxil_spv_srv_vulkan_binding::default();
    match place(st, &d3d(Class::Srv, d)) {
        Some(p) => {
            fill(&mut out.buffer_binding, p);
            1
        }
        None => 0,
    }
}

/// # Safety
/// As [`srv_cb`].
unsafe extern "C" fn uav_cb(
    ud: *mut c_void,
    d: *const sys::dxil_spv_uav_d3d_binding,
    out: *mut sys::dxil_spv_uav_vulkan_binding,
) -> u8 {
    // SAFETY: see the function's contract.
    let (st, d, out) = unsafe { (&mut *ud.cast::<State>(), &*d, &mut *out) };
    *out = sys::dxil_spv_uav_vulkan_binding::default();
    if d.has_counter != 0 {
        st.errors.push("a UAV with a counter is not supported by the layout".into());
        return 0;
    }
    match place(st, &d3d(Class::Uav, &d.d3d_binding)) {
        Some(p) => {
            fill(&mut out.buffer_binding, p);
            1
        }
        None => 0,
    }
}

/// # Safety
/// As [`srv_cb`].
unsafe extern "C" fn sampler_cb(
    ud: *mut c_void,
    d: *const sys::dxil_spv_d3d_binding,
    out: *mut sys::dxil_spv_vulkan_binding,
) -> u8 {
    // SAFETY: see the function's contract.
    let (st, d, out) = unsafe { (&mut *ud.cast::<State>(), &*d, &mut *out) };
    match place(st, &d3d(Class::Sampler, d)) {
        Some(p) => {
            fill(out, p);
            1
        }
        None => 0,
    }
}

/// # Safety
/// As [`srv_cb`].
unsafe extern "C" fn cbv_cb(
    ud: *mut c_void,
    d: *const sys::dxil_spv_d3d_binding,
    out: *mut sys::dxil_spv_cbv_vulkan_binding,
) -> u8 {
    // SAFETY: see the function's contract.
    let (st, d, out) = unsafe { (&mut *ud.cast::<State>(), &*d, &mut *out) };
    match place(st, &d3d(Class::Cbv, d)) {
        Some(Place::PushConstants { offset_words }) => {
            out.push_constant = sys::DXIL_SPV_TRUE;
            out.vulkan.offset_in_words = offset_words;
            1
        }
        Some(p) => {
            out.push_constant = sys::DXIL_SPV_FALSE;
            let mut b = sys::dxil_spv_vulkan_binding::default();
            fill(&mut b, p);
            out.vulkan.uniform_binding = b;
            1
        }
        None => 0,
    }
}

/// # Safety
/// `ud` is the `State` of the thread's running conversion; `msg` is a NUL-terminated string.
unsafe extern "C" fn log_cb(ud: *mut c_void, _level: i32, msg: *const std::ffi::c_char) {
    // SAFETY: see the function's contract.
    let (st, msg) = unsafe { (&mut *ud.cast::<State>(), CStr::from_ptr(msg)) };
    if st.log.len() < 16 {
        st.log.push(msg.to_string_lossy().trim().to_owned());
    }
}

/// Owns a parsed blob.
struct Blob(sys::dxil_spv_parsed_blob);
impl Drop for Blob {
    fn drop(&mut self) {
        // SAFETY: the blob came from a successful parse and is freed once.
        unsafe { sys::dxil_spv_parsed_blob_free(self.0) }
    }
}

/// Owns a converter.
struct Converter(sys::dxil_spv_converter);
impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: the converter came from a successful create and is freed once.
        unsafe { sys::dxil_spv_converter_free(self.0) }
    }
}

fn add_option<T>(c: &Converter, opt: &T) -> Result<(), SpirvError> {
    // SAFETY: `opt` points at a repr(C) option struct whose first field is its type tag.
    let r = unsafe { sys::dxil_spv_converter_add_option(c.0, (opt as *const T).cast()) };
    if r == sys::DXIL_SPV_SUCCESS {
        Ok(())
    } else {
        Err(SpirvError::Rejected(format!("option not accepted ({r})")))
    }
}

fn fail_text(st: &State, code: i32) -> String {
    let mut s = format!("dxil-spirv result {code}");
    if !st.errors.is_empty() {
        s.push_str("; unmapped: ");
        s.push_str(&st.errors.join(" | "));
    }
    if !st.log.is_empty() {
        s.push_str("; log: ");
        s.push_str(&st.log.join(" | "));
    }
    s
}

impl DxilSpirv {
    /// Converts a DXIL container (the bytes of `HostShader::dxil`, or a dumped one).
    pub fn convert_bytes(&self, dxil: &[u8]) -> Result<Spirv, SpirvError> {
        let mut st = State::default();
        // SAFETY: `st` outlives the conversion below, and the callback is removed before it is read again.
        unsafe { sys::dxil_spv_set_thread_log_callback(Some(log_cb), (&mut st as *mut State).cast()) };
        let r = self.run(dxil, &mut st);
        // SAFETY: clears the thread's callback so it does not point at `st` after this function.
        unsafe { sys::dxil_spv_set_thread_log_callback(None, std::ptr::null_mut()) };
        r
    }

    fn run(&self, dxil: &[u8], st: &mut State) -> Result<Spirv, SpirvError> {
        let mut blob = std::ptr::null_mut();
        // SAFETY: the pointer and length describe `dxil`; `blob` is written on success.
        let r = unsafe { sys::dxil_spv_parse_dxil_blob(dxil.as_ptr().cast(), dxil.len(), &mut blob) };
        if r != sys::DXIL_SPV_SUCCESS {
            return Err(SpirvError::Rejected(format!("parse: {}", fail_text(st, r))));
        }
        let blob = Blob(blob);
        let mut conv = std::ptr::null_mut();
        // SAFETY: `blob.0` is a live parsed blob; `conv` is written on success.
        let r = unsafe { sys::dxil_spv_create_converter(blob.0, &mut conv) };
        if r != sys::DXIL_SPV_SUCCESS {
            return Err(SpirvError::Rejected(format!("create: {}", fail_text(st, r))));
        }
        let c = Converter(conv);
        let ud = (st as *mut State).cast::<c_void>();
        // SAFETY: `c.0` is live; the callbacks are `extern "C"` with the declared signatures and `ud`
        // stays valid until `run` returns, which is after the last callback.
        unsafe {
            sys::dxil_spv_converter_set_srv_remapper(c.0, srv_cb, ud);
            sys::dxil_spv_converter_set_uav_remapper(c.0, uav_cb, ud);
            sys::dxil_spv_converter_set_sampler_remapper(c.0, sampler_cb, ud);
            sys::dxil_spv_converter_set_cbv_remapper(c.0, cbv_cb, ud);
            sys::dxil_spv_converter_set_root_descriptor_count(c.0, Layout::ROOT_VIEW_SLOTS);
            sys::dxil_spv_converter_set_root_constant_word_count(c.0, Layout::PUSH_USER_DATA_WORDS);
        }
        add_option(&c, &sys::OptionU32 { ty: sys::option::SSBO_ALIGNMENT, value: 1 })?;
        add_option(&c, &sys::OptionBool { ty: sys::option::PHYSICAL_STORAGE_BUFFER, value: 1 })?;
        add_option(
            &c,
            &sys::OptionBool2 { ty: sys::option::SCALAR_BLOCK_LAYOUT, a: 1, b: 1 },
        )?;
        add_option(
            &c,
            &sys::OptionSubgroupProperties { ty: sys::option::SUBGROUP_PROPERTIES, minimum_size: 32, maximum_size: 64 },
        )?;
        add_option(&c, &sys::OptionBool { ty: sys::option::SHADER_DEMOTE_TO_HELPER, value: 1 })?;
        add_option(
            &c,
            &sys::OptionBool { ty: sys::option::TYPED_UAV_READ_WITHOUT_FORMAT, value: 1 },
        )?;
        // SAFETY: `c.0` is live.
        let r = unsafe { sys::dxil_spv_converter_run(c.0) };
        if r != sys::DXIL_SPV_SUCCESS {
            return Err(SpirvError::Rejected(fail_text(st, r)));
        }
        if !st.errors.is_empty() {
            return Err(SpirvError::Rejected(fail_text(st, 0)));
        }
        let mut out = sys::dxil_spv_compiled_spirv { data: std::ptr::null(), size: 0 };
        // SAFETY: `c.0` ran successfully; `out` is written.
        let r = unsafe { sys::dxil_spv_converter_get_compiled_spirv(c.0, &mut out) };
        if r != sys::DXIL_SPV_SUCCESS || out.data.is_null() || !out.size.is_multiple_of(4) {
            return Err(SpirvError::Rejected(fail_text(st, r)));
        }
        // SAFETY: dxil-spirv returns `size` bytes at `data`, valid until the converter is freed; the
        // buffer is 4-byte aligned (a std::vector<uint32_t>), and it is copied here.
        let words = unsafe { std::slice::from_raw_parts(out.data.cast::<u32>(), out.size / 4) }.to_vec();
        let mut entry = std::ptr::null();
        // SAFETY: as above; the string is valid until the converter is freed.
        let entry_point = unsafe {
            if sys::dxil_spv_converter_get_compiled_entry_point(c.0, &mut entry) == sys::DXIL_SPV_SUCCESS
                && !entry.is_null()
            {
                CStr::from_ptr(entry).to_string_lossy().into_owned()
            } else {
                "main".to_owned()
            }
        };
        // SAFETY: `blob.0` is live.
        let stage = Stage::from_raw(unsafe { sys::dxil_spv_parsed_blob_get_shader_stage(blob.0) });
        let (mut x, mut y, mut z) = (0u32, 0u32, 0u32);
        // SAFETY: `c.0` ran; the three pointers are valid.
        let workgroup = (unsafe {
            sys::dxil_spv_converter_get_compute_workgroup_dimensions(c.0, &mut x, &mut y, &mut z)
        } == sys::DXIL_SPV_SUCCESS
            && stage == Stage::Compute)
            .then_some([x, y, z]);
        // A read past the stage's user data words (one group's block, both blocks for compute) would read
        // words of another stage's group or lie outside the push constants: refuse it.
        let base = Layout::user_data_word_offset(stage);
        let first = Layout::ROOT_VIEW_SLOTS + base;
        let words_allowed = Layout::user_data_words(stage);
        let past = first + words_allowed;
        if let Some(m) = crate::spirv::push_constant_members(&words)
            .into_iter()
            .find(|&m| m >= Layout::ROOT_VIEW_SLOTS && !(first..past).contains(&m))
        {
            return Err(SpirvError::Rejected(format!(
                "{stage:?} reads push constant member {m}, outside its {words_allowed} user data words"
            )));
        }
        let mut wave = 0u32;
        // SAFETY: `c.0` ran; `wave` is valid.
        let required_wave_size = if stage == Stage::Compute
            && unsafe { sys::dxil_spv_converter_get_compute_required_wave_size(c.0, &mut wave) }
                == sys::DXIL_SPV_SUCCESS
        {
            wave
        } else {
            0
        };
        // SAFETY: `c.0` ran.
        let uses_subgroup_size = unsafe { sys::dxil_spv_converter_uses_subgroup_size(c.0) } != 0;
        Ok(Spirv {
            words,
            entry_point,
            stage,
            workgroup,
            required_wave_size,
            uses_subgroup_size,
            usage: std::mem::take(&mut st.usage),
        })
    }
}

impl DxilToSpirv for DxilSpirv {
    fn convert(&self, dxil: &Dxil) -> Result<Spirv, SpirvError> {
        self.convert_bytes(dxil.bytes())
    }

    fn name(&self) -> String {
        format!("dxil-spirv {} ({})", library_version(), sys::COMMIT)
    }
}
