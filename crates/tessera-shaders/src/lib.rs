//! Console shader to DXIL to SPIR-V (architecture section 6.5, decision D7).
//!
//! - [`translate`] wraps the vendored VIctory translator: console container in, DXIL container and
//!   binding description out.
//! - [`layout`] is tessera's Vulkan binding layout for the translator's D3D12 contract.
//! - [`spirv`] is the DXIL to SPIR-V step; the linked backend (`DxilSpirv`) needs feature `dxil-spirv`.
//! - [`Cache`] stores byte strings on disk keyed by a BLAKE3 hash. [`ShaderCache`] keeps converted shaders
//!   in it. The directory comes from the caller; the binaries read it from `TESSERA_DATA_DIR`. It is
//!   never a path inside the repository.

pub mod cache;
pub mod compiled;
pub mod heap_clamp;
#[cfg(feature = "dxil-spirv")]
pub mod dxil_spirv;
pub mod layout;
pub mod spirv;

pub use cache::{Cache, CacheError, Key};
pub use compiled::{Compiled, Origin, ShaderCache, spirv_key};
pub use layout::Layout;
#[cfg(feature = "dxil-spirv")]
pub use dxil_spirv::DxilSpirv;

use victory_shader::emit::HostShader;

/// What the translator failed on.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The translator rejected the container.
    #[error("shader translation failed: {0}")]
    Translate(#[from] victory_shader::ShaderError),
    /// The cache could not be read or written.
    #[error(transparent)]
    Cache(#[from] CacheError),
    /// The DXIL to SPIR-V step failed.
    #[error(transparent)]
    Spirv(#[from] spirv::SpirvError),
}

/// A translated shader: the DXIL container and everything the host binds for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dxil {
    /// The translator's full answer (stage, DXIL bytes, user-data layout, samplers, root views).
    pub shader: HostShader,
}

impl Dxil {
    /// The DXIL container bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.shader.dxil
    }
}

/// Translates a console shader container to DXIL.
///
/// The input is the container bytes exactly as the title passes them at pipeline creation. The
/// translator reads process-wide settings and `VICTORY_*` environment switches; they are part of the
/// cache key through [`translator_fingerprint`].
pub fn translate(container: &[u8]) -> Result<Dxil, Error> {
    Ok(Dxil { shader: victory_shader::emit::translate(container)? })
}

/// Bytes that change whenever the translator's source, build kind or switches change. Mix them into any
/// cache key for translator output.
pub fn translator_fingerprint() -> Vec<u8> {
    let mut v = victory_shader::TRANSLATOR_VERSION.to_le_bytes().to_vec();
    v.extend(victory_shader::emit::translation_fingerprint());
    v
}

/// The cache key for the translation of `container`: BLAKE3 over the fingerprint and the container.
pub fn translation_key(container: &[u8]) -> Key {
    let mut h = blake3::Hasher::new();
    let fp = translator_fingerprint();
    h.update(&(fp.len() as u64).to_le_bytes());
    h.update(&fp);
    h.update(container);
    Key(*h.finalize().as_bytes())
}
