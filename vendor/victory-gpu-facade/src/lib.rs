//! What the vendored VIctory HLE sees as `victory-gpu`.
//!
//! The HLE reaches VIctory's GPU layer through about 25 names (docs/research/03, section 1.2). This
//! crate gives the same names with the same module paths. The D3D12.X device is `tessera-shim`'s;
//! everything that existed to copy title memory to a host GPU (shadow, watch, guards) is a stub
//! here, because in this build nothing copies title memory. Each stub says what VIctory's original
//! did and why doing nothing is right now. The record of the decisions is
//! docs/research/16-vendored-hle.md.

pub mod console;
pub mod device;
pub mod memory_notices;
pub mod object;
pub mod pipeline;
pub mod pool_bridge;
pub mod port_descriptors;
pub mod queue_backend;
pub mod resource;
pub mod root;
pub mod shader_cache;
pub mod timeline;
pub mod titlewrite;
pub mod waits;

pub use memory_notices::*;

use std::sync::atomic::{AtomicU64, Ordering};

/// Whether we run under Wine (its ntdll exports `wine_get_version`). Same code as VIctory's.
#[cfg(windows)]
pub fn on_wine() -> bool {
    use std::sync::LazyLock;

    static WINE: LazyLock<bool> = LazyLock::new(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    });
    *WINE
}

/// A host GPU failure handler (the shim keeps it; nothing in the shim can fail that way yet).
#[cfg(windows)]
pub use tessera_shim::hooks::on_failure;

/// Presents the title has made (the counting backend counts them, `queue_backend`).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn count_present() -> u64 {
    PRESENTS.fetch_add(1, Ordering::Relaxed) + 1
}

/// Frames the title has begun, for logs. VIctory returned its frame clock's count; the shim has no
/// frame clock yet (SetFrameIntervalX and its siblings are unfilled), so this is the presents seen.
// shortcut: counts presents, not waits that ended.
pub fn frames_begun() -> u64 {
    PRESENTS.load(Ordering::Relaxed)
}

/// Diagnostics (`VICTORY_PROBE`): VIctory timed a system call that changes a mapping. Nothing here.
pub fn probe_mapping(_call: u32) -> ProbeSpan {
    ProbeSpan
}

/// A span of [`probe_mapping`].
pub struct ProbeSpan;

/// Whether `switch` is on now, if VIctory's A/B tool owned it. Nothing is, here.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn switched(_switch: &str) -> Option<bool> {
    None
}

/// What the frame is at, for the sampling profiler. VIctory's frame phases are its GPU layer's.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn frame_phase() -> u32 {
    0
}
