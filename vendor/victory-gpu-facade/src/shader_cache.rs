//! VIctory's shader cache translated the title's shaders to host D3D12 shaders. There is no host
//! D3D12 pipeline here, so there is nothing to cache: `victory translate` and `victory warm` have
//! no effect, and the translation commands report that.

use std::path::PathBuf;

pub fn use_shader_cache(_dir: PathBuf) {}

/// Cached translations from an earlier build, translated again, and different.
pub fn stale_counts() -> (u64, u64, u64) {
    (0, 0, 0)
}

pub fn precompile(_container: &[u8]) -> Result<bool, String> {
    Err("this build has no host shader translation (tessera facade)".into())
}
