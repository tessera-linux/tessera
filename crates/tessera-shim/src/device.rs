//! Device entry points used by the console API crate and the standalone DLL.

use crate::diag::invalid;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use tessera_proto::object::ObjectId;

use crate::backend::{Backend, Context, NullBackend};
use crate::object::*;
use crate::{definitions, diag, frame, list, pipelines, queue, resources};

pub const CHECKED_VERSION: u32 = 0x0002_0004;
pub const DEVICE11_IID: Iid = ids::DEVICE[9];

#[unsafe(no_mangle)]
pub static IID_ID3D12Device: Iid = ids::DEVICE_BASE;
pub use IID_ID3D12Device as IID;

#[repr(C)]
struct Device {
    header: ObjectHeader,
    null_constant_buffer: u64,
    out_of_line: [u32; 16],
}

const _: () = {
    assert!(size_of::<Device>() == 0x58);
    assert!(std::mem::offset_of!(Device, null_constant_buffer) == 0x10);
    assert!(std::mem::offset_of!(Device, out_of_line) == 0x18);
};

// The title-visible Device ends at 0x58. The shim's state follows it.
#[repr(C)]
struct OwnedDevice {
    device: Device,
    context: Context,
    debug_flags: AtomicU32,
    pacer: crate::ledger::Tracked<frame::Pacer>,
}

pub(crate) fn pacer(this: This) -> &'static crate::ledger::Tracked<frame::Pacer> {
    &abi::<OwnedDevice>(this).pacer
}

pub(crate) fn context(this: This) -> &'static Context {
    &abi::<OwnedDevice>(this).context
}

/// Creates a device using a supplied batch backend.
///
/// # Safety
/// The arguments must be valid for reads of the creation version and IID and for writing one
/// object pointer to `out`. The resulting object follows the COM reference-counting contract.
pub unsafe fn create_with_backend(
    parameters: *const u32,
    iid: *const Iid,
    out: Out,
    backend: Box<dyn Backend>,
) -> HRESULT {
    write(out, ptr::null());
    let (Some(version), Some(iid)) = (read(parameters), read(iid)) else {
        return invalid!();
    };
    if !ids::DEVICE.contains(&iid) {
        return E_NOINTERFACE;
    }
    if out.is_null() {
        return S_FALSE;
    }
    if version != CHECKED_VERSION {
        // shortcut: VIctory accepts other versions. Layouts from different versions may use different offsets.
        crate::log::shim_log!(
            "tessera-shim: device version {version:#x} differs from {CHECKED_VERSION:#x}"
        );
    }
    let mut out_of_line = [0; 16];
    out_of_line[0] = 1;
    let device = OwnedDevice {
        device: Device {
            header: ObjectHeader::new(&TABLE),
            null_constant_buffer: 0,
            out_of_line,
        },
        context: Context::new(iid == DEVICE11_IID, backend),
        debug_flags: AtomicU32::new(0),
        pacer: crate::ledger::Tracked::new(crate::ledger::LockId::Pacer, frame::new_pacer()),
    };
    diag::device_created(&format!(
        "version={version:#x} layout={} backend={} completes_immediately={}",
        if device.context.newer { "newer" } else { "older" },
        device.context.backend.name(),
        device.context.backend.completes_immediately(),
    ));
    let this = allocate(ptr::null(), DEVICE, ObjectId::NULL, device);
    // The completion thread holds the context's address; the allocation does not move.
    context(this).start_pump();
    write(out, this);
    S_OK
}

/// The backend of the standalone DLL: the null backend, or with `TESSERA_BACKEND=native` the Wine unix library
/// (`TESSERA_NATIVE_SO` names it, else it is beside the executable; `TESSERA_TITLE_RANGE=<base>:<span>` sets the title range,
/// else the derived default with nothing reserved). Used by the Wine self-test of the live link; the game takes the facade's
/// choice (`vendor/victory-gpu-facade/src/device.rs`).
fn dll_backend() -> Box<dyn Backend> {
    #[cfg(windows)]
    if std::env::var("TESSERA_BACKEND").is_ok_and(|v| v.trim() == "native") {
        let ((base, span), _) = crate::unix::title_range(0, std::env::var("TESSERA_TITLE_RANGE").ok().as_deref());
        let path = std::env::var("TESSERA_NATIVE_SO").ok();
        let mode = window_mode();
        match crate::unix::UnixLibrary::connect(path.as_deref(), base, span, mode.live_flags()) {
            Ok(lib) => return Box::new(lib.with_window(mode, Box::<crate::window::SystemHost>::default(), crate::window::Timing::default())),
            Err(why) => {
                eprintln!("tessera-shim: the native backend cannot start: {why}");
                std::process::exit(86);
            }
        }
    }
    Box::<NullBackend>::default()
}

/// Where the pictures go: `TESSERA_WINDOW=title|own|off` (default `title`; the older `1` and `0` mean `own` and `off`).
/// An unknown value is `title` with a log line.
pub fn window_mode() -> tessera_proto::native::WindowMode {
    use tessera_proto::native::WindowMode;
    let text = std::env::var("TESSERA_WINDOW").ok();
    WindowMode::parse(text.as_deref()).unwrap_or_else(|| {
        crate::log::shim_log!("tessera-shim: TESSERA_WINDOW={:?} is not title, own or off; using title", text.unwrap_or_default());
        WindowMode::Title
    })
}

/// Ends the native renderer in an orderly way before the process ends (see [`crate::unix::shutdown_native`]). The Wine
/// self-test calls it before it returns from `main`.
#[unsafe(no_mangle)]
pub extern "system" fn tessera_shim_shutdown() {
    crate::unix::shutdown_native();
}

/// Creates the D3D12.X device with the null backend (or the native one, see [`dll_backend`]).
///
/// # Safety
/// The caller must follow the pointer and lifetime contract of [`create_with_backend`].
#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D12XboxCreateDevice(
    _: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    // SAFETY: this export has the same pointer contract as create_with_backend.
    unsafe { create_with_backend(parameters, iid, out, dll_backend()) }
}
pub use D3D12XboxCreateDevice as create;

#[repr(C)]
pub struct VirtualMemory {
    pub flags: u32,
    pub page_table_pages: u32,
    pub preserved_bytes: u32,
    pub lowest: u64,
    pub highest: u64,
}

const _: () = assert!(size_of::<VirtualMemory>() == 0x20);

/// Reports the address range available for graphics allocations.
///
/// # Safety
/// `config` must be null or writable as a `VirtualMemory` value.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D12ConfigureVirtualMemoryX(config: *mut VirtualMemory) -> HRESULT {
    // SAFETY: the caller provides the full ABI structure or null.
    let Some(config) = (unsafe { config.as_mut() }) else {
        return invalid!();
    };
    (config.lowest, config.highest) = user_space();
    S_OK
}
pub use D3D12ConfigureVirtualMemoryX as configure_virtual_memory;

fn user_space() -> (u64, u64) {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemInfo {
            arch: u32,
            page_size: u32,
            lowest: usize,
            highest: usize,
            processor_mask: usize,
            processor_count: u32,
            processor_type: u32,
            allocation_granularity: u32,
            processor_level: u16,
            processor_revision: u16,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetSystemInfo(info: *mut SystemInfo);
        }
        let mut info = std::mem::MaybeUninit::<SystemInfo>::uninit();
        // SAFETY: GetSystemInfo writes the returned ABI structure to this allocation.
        let info = unsafe {
            GetSystemInfo(info.as_mut_ptr());
            info.assume_init()
        };
        (info.lowest as u64, info.highest as u64)
    }
    #[cfg(not(windows))]
    (0x1_0000, 0x7fff_fffe_ffff)
}

/// Writes the submitted null-backend batches as a tessera trace.
///
/// # Safety
/// `this` is a live shim device and `path` is a null-terminated UTF-8 path.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn tessera_shim_dump_trace(this: This, path: *const c_char) -> HRESULT {
    if this.is_null() || path.is_null() {
        return invalid!();
    }
    // SAFETY: the caller supplies a null-terminated path.
    let Ok(path) = (unsafe { CStr::from_ptr(path) }).to_str() else {
        return invalid!();
    };
    let context = context(this);
    if context.submit(&[], &[]).is_err() {
        return E_NOTIMPL;
    }
    match context.backend.dump(std::path::Path::new(path)) {
        Ok(()) => S_OK,
        Err(error) => {
            crate::log::shim_log!("tessera-shim: could not dump trace: {error}");
            E_FAIL
        }
    }
}

extern "system" fn node_count(_: This) -> u32 {
    1
}

extern "system" fn removed_reason(_: This) -> HRESULT {
    S_OK
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FeatureLevels {
    count: u32,
    requested: *const u32,
    highest: u32,
}

extern "system" fn check_feature_support(
    _: This,
    feature: u32,
    data: *mut c_void,
    size: u32,
) -> HRESULT {
    diag::note(DEVICE, 0x68 / 8);
    const OPTIONS: [u32; 16] = [1, 1, 2, 3, 3, 1, 1, 1, 3, 40, 0, 0, 0, 0, 1, 2];
    let expected = match feature {
        0 => size_of_val(&OPTIONS),
        1 | 4 => 16,
        2 => size_of::<FeatureLevels>(),
        3 => 12,
        _ => return E_NOTIMPL,
    };
    if data.is_null() || size as usize != expected {
        return invalid!();
    }
    match feature {
        0 => write(data.cast(), OPTIONS),
        1 => {
            let words = read::<[u32; 4]>(data.cast()).unwrap();
            if words[0] != 0 {
                return invalid!();
            }
            write(data.cast(), [0u32, 0, 1, 1]);
        }
        2 => {
            let mut levels = read::<FeatureLevels>(data.cast()).unwrap();
            if levels.requested.is_null() {
                return invalid!();
            }
            let highest = slice(levels.requested, levels.count as usize)
                .iter()
                .copied()
                .filter(|&level| level <= 0xc200)
                .max();
            let Some(highest) = highest else {
                return 0x887a_0004_u32 as i32;
            };
            levels.highest = highest;
            write(data.cast(), levels);
        }
        3 => {
            let [format, _, _] = read::<[u32; 3]>(data.cast()).unwrap();
            // shortcut: this is VIctory's broad format answer. A backend with fewer formats can reject a later use.
            write(data.cast(), [format, 0x7fff_ffff, 0xffff]);
        }
        _ => {
            let [format, count, flags, _] = read::<[u32; 4]>(data.cast()).unwrap();
            write(
                data.cast(),
                [
                    format,
                    count,
                    flags,
                    u32::from(matches!(count, 1 | 2 | 4 | 8)),
                ],
            );
        }
    }
    S_OK
}

extern "system" fn unknown_pipeline<const SLOT: usize>(
    _: This,
    _: *const c_void,
    _: *const Iid,
    out: Out,
) -> HRESULT {
    write(out, ptr::null());
    missing::<DEVICE, SLOT, false>()
}

/// `SetDebugErrorFilterX`: a debug-only setting, accepted and ignored as VIctory does.
extern "system" fn ignore_filter() -> HRESULT {
    S_OK
}

extern "system" fn adapter_luid(_: This) -> u64 {
    crate::dxgi::ADAPTER_LUID
}

extern "system" fn set_debug_flags(this: This, flags: u32) {
    // shortcut: this stores the flags. Validation effects require a backend that supports them.
    abi::<OwnedDevice>(this)
        .debug_flags
        .store(flags, Ordering::Relaxed);
}

extern "system" fn debug_flags(this: This) -> u32 {
    abi::<OwnedDevice>(this).debug_flags.load(Ordering::Relaxed)
}

extern "system" fn matching_identifier(_: This, _: u32, _: *const c_void) -> i32 {
    missing::<DEVICE, 103, false>();
    1
}

static TABLE: Table = {
    let mut t = table(DEVICE, false);
    install!(t;
        0x38 => node_count, 0x40 => queue::create, 0x48 => list::create_allocator,
        0x50 => pipelines::graphics, 0x58 => pipelines::compute, 0x60 => list::create,
        0x68 => check_feature_support, 0x70 => definitions::descriptor_heap, 0x78 => definitions::increment_size,
        0x80 => definitions::root_signature, 0x88 => definitions::cbv, 0x90 => definitions::srv,
        0x98 => definitions::uav, 0xa0 => definitions::rtv, 0xa8 => definitions::dsv,
        0xb0 => definitions::sampler, 0xb8 => definitions::copy_descriptors, 0xc0 => definitions::copy_simple,
        0xc8 => resources::allocation_info, 0xd0 => resources::custom_heap_properties,
        0xd8 => resources::committed, 0xe0 => resources::create_heap, 0xe8 => resources::placed,
        0x120 => queue::create_fence, 0x128 => removed_reason, 0x130 => resources::copyable_footprints,
        0x138 => definitions::query_heap, 0x148 => definitions::command_signature, 0x158 => adapter_luid,
        0x180 => queue::create_x, 0x1a0 => set_debug_flags, 0x1a8 => debug_flags, 0x1c8 => unknown_pipeline::<57>, 0x1e8 => definitions::sampler_x,
        0x1f0 => pipelines::compute_x, 0x218 => unknown_pipeline::<67>,
        0x228 => ignore_filter,
        0x270 => frame::set_interval, 0x278 => frame::schedule, 0x280 => frame::wait,
        0x288 => frame::statistics,
        0x230 => definitions::placed_srv, 0x238 => definitions::placed_uav, 0x248 => list::create_x,
        0x250 => resources::register_page_pool, 0x258 => resources::unregister_page_pool,
        0x260 => resources::committed, 0x2b0 => pipelines::stream,
        0x2f8 => resources::allocation_info1, 0x338 => matching_identifier, 0x360 => resources::allocation_info2,
        0x380 => resources::copyable_footprints, 0x3f8 => resources::committed3,
        0x410 => definitions::sampler2, 0x428 => resources::addressed,
    );
    t
};
