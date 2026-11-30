//! Host pipeline caches. None here (see `shader_cache`).

use std::path::{Path, PathBuf};

pub fn use_pipeline_cache(_dir: PathBuf) {}

/// Called on exit (the HLE's `end`, just before it terminates the process). There is no host pipeline cache here; the native
/// renderer is shut down instead, so that no thread of the title is inside a call of the unix library when the process ends.
pub fn save_pipeline_cache() {
    tessera_shim::hooks::shutdown_native();
}

/// VIctory's list of the pipelines the title is known to make, and `victory warm` making them ahead
/// of a run.
pub mod known {
    use super::*;

    pub fn flush() {}

    pub fn flush_on_gpu_failure() {}

    pub fn count(_dir: &Path) -> usize {
        0
    }

    pub fn keys(_dir: &Path) -> Vec<String> {
        Vec::new()
    }

    pub fn fingerprint() -> String {
        "tessera-facade".into()
    }

    pub fn use_translations(_dir: PathBuf) {}

    pub fn make(_dir: &Path, _which: &[usize], _each: impl FnMut(usize, Option<(f64, bool)>)) {}
}
