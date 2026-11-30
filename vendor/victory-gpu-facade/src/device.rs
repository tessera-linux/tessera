//! The device entry points: tessera-shim's, over the counting backend of [`crate::queue_backend`].
//! The shim writes the device-creation line, the first-Present line, a line every 60 presents and the
//! line for each unfilled slot (`tessera-shim: ...`); this file routes those lines into VIctory's log.

use std::ffi::c_void;
use std::sync::Once;

use crate::object::{HRESULT, Iid, Object};

pub use tessera_shim::device::{IID, configure_virtual_memory};

/// The shim's lines go to VIctory's logger (`tracing`, standard error under the launcher).
fn log_line(line: &str) {
    tracing::info!("{line}");
}

/// `D3D12XboxCreateDevice`. VIctory's `device::create` made its host-D3D12 device here; this one
/// makes the shim's device over a backend that counts the records and draws nothing.
// The title calls this through the console API table, not from Rust; the shim checks the pointers.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn create(
    _adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HRESULT {
    static SETUP: Once = Once::new();
    SETUP.call_once(|| {
        tessera_shim::set_logger(log_line);
        let (video, system) = crate::console::current().title_memory();
        tessera_shim::hooks::set_title_memory(video, system);
    });
    let backend = choose_backend();
    // SAFETY: the pointers are the title's, with the contract of D3D12XboxCreateDevice that the shim
    // documents (`create_with_backend`); the shim checks them for null.
    unsafe { tessera_shim::device::create_with_backend(parameters, iid, out, backend) }
}

/// The backend behind the device, from `TESSERA_BACKEND`: `null` (the default; the counting backend, which draws nothing and
/// is what the boot runs use) or `native` (the batches go to the Wine unix library, `tessera_native.so`, which renders them).
/// A native backend that cannot be made ends the process with status 86 and a line saying why: a launcher that asked for it
/// must not run on silently without it.
fn choose_backend() -> Box<dyn tessera_shim::backend::Backend> {
    match std::env::var("TESSERA_BACKEND").as_deref().map(str::trim) {
        Ok("native") => connect_native(),
        Ok("null" | "") | Err(_) => Box::new(crate::queue_backend::CountingBackend::new()),
        Ok(other) => {
            tracing::error!("tessera: TESSERA_BACKEND={other:?} is not null or native");
            eprintln!("tessera: TESSERA_BACKEND={other:?} is not null or native; ending the run (exit 86)");
            std::process::exit(86);
        }
    }
}

#[cfg(windows)]
fn connect_native() -> Box<dyn tessera_shim::backend::Backend> {
    use tessera_shim::unix::{UnixLibrary, title_range};
    let high = crate::title_memory_high_water();
    let ((base, span), how) = title_range(high, std::env::var("TESSERA_TITLE_RANGE").ok().as_deref());
    let mode = tessera_shim::device::window_mode();
    let mut flags = mode.live_flags();
    if std::env::var("TESSERA_LIVE_BLOCK_PIPELINES").is_ok_and(|v| v == "1") {
        flags |= tessera_proto::native::LIVE_BLOCK_PIPELINES;
    }
    let backend = crate::pool_bridge::connect_live(base, span, flags)
        .unwrap_or_else(|| {
            let path = std::env::var("TESSERA_NATIVE_SO").ok();
            tracing::info!("tessera: native backend: title range {base:#x}..{:#x} ({how}; highest title memory seen {high:#x}), unix library {}", base + span, path.as_deref().unwrap_or("beside the executable"));
            UnixLibrary::connect(path.as_deref(), base, span, flags)
        });
    match backend {
        Ok(lib) => {
            tracing::info!("tessera: window mode {mode:?} (TESSERA_WINDOW=title|own|off)");
            register_exit_shutdown();
            Box::new(lib.with_window(mode, Box::<tessera_shim::window::SystemHost>::default(), tessera_shim::window::Timing::default()))
        }
        Err(why) => {
            tracing::error!("tessera: the native backend cannot start: {why}");
            eprintln!("tessera: the native backend cannot start: {why}; ending the run (exit 86)");
            std::process::exit(86);
        }
    }
}

/// The native renderer is shut down when the process ends through the C runtime's `exit` (the HLE's `end` calls
/// `pipeline::save_pipeline_cache`, which shuts it down as well; a `TerminateProcess` from the title itself reaches neither).
#[cfg(windows)]
fn register_exit_shutdown() {
    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> i32;
    }
    extern "C" fn at_exit() {
        tessera_shim::hooks::shutdown_native();
    }
    // SAFETY: registers a plain function with the C runtime.
    unsafe { atexit(at_exit) };
}

#[cfg(not(windows))]
fn connect_native() -> Box<dyn tessera_shim::backend::Backend> {
    eprintln!("tessera: the native backend needs Wine; ending the run (exit 86)");
    std::process::exit(86);
}
