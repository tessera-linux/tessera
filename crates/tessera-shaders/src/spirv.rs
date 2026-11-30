//! The DXIL to SPIR-V step (decision D7, architecture section 6.5).
//!
//! dxil-spirv is called through its C API from `dxil-spirv-sys`. [`crate::layout::Layout`] says where every
//! resource of the translator's contract lives in Vulkan; the remap callbacks of the linked backend
//! (`dxil_spirv.rs`, feature `dxil-spirv`) apply it. Without the feature only [`Unlinked`] exists and every
//! conversion fails with [`SpirvError::NotLinked`].

use crate::Dxil;
use crate::layout::{Layout, Place, Stage};

/// Why a conversion did not produce SPIR-V.
#[derive(Debug, thiserror::Error)]
pub enum SpirvError {
    /// The backend is not linked in this build.
    #[error("dxil-spirv is not linked in this build")]
    NotLinked,
    /// The converter refused the DXIL, or an access had no place in the layout.
    #[error("dxil-spirv rejected the shader: {0}")]
    Rejected(String),
}

/// What a converted shader reads, so the renderer can bind only that.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Bit `s` is set when descriptor set `s` of the layout is read through the heap.
    pub heap_sets: u32,
    /// Bit `i` is set when root view slot `i` is read (its address must be in the push constants).
    pub root_view_slots: u32,
    /// Bit `n` is set when binding `n` of the system set is read (0: `t255`, 1: `t254`, 2: `u253`).
    pub system: u32,
    /// Bit `n` is set when immediate sampler `s<n>` is read.
    pub immediate_samplers: u32,
    /// True when the shader reads user data.
    pub user_data: bool,
}

impl Usage {
    /// Notes one access.
    pub fn record(&mut self, p: &Place) {
        match *p {
            Place::Heap { set, .. } => self.heap_sets |= 1 << set,
            Place::Fixed { set, binding, .. } if set == Layout::SET_SYSTEM => {
                self.system |= 1 << binding;
            }
            Place::Fixed { set, binding, .. } if set == Layout::SET_IMMEDIATE_SAMPLERS => {
                self.immediate_samplers |= 1u32.checked_shl(binding).unwrap_or(0);
            }
            Place::Fixed { .. } => {}
            Place::RootView { slot } => self.root_view_slots |= 1 << slot,
            Place::PushConstants { .. } => self.user_data = true,
        }
    }
}

/// SPIR-V for one shader and what the pipeline needs to know about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spirv {
    /// The module as 32-bit words.
    pub words: Vec<u32>,
    /// The entry point name.
    pub entry_point: String,
    /// The stage.
    pub stage: Stage,
    /// The compute workgroup size.
    pub workgroup: Option<[u32; 3]>,
    /// Non-zero when the shader needs this subgroup size (`requiredSubgroupSize`).
    pub required_wave_size: u32,
    /// True when the shader reads the `SubgroupSize` built-in, which needs `ALLOW_VARYING_SUBGROUP_SIZE`.
    pub uses_subgroup_size: bool,
    /// What the shader reads.
    pub usage: Usage,
}

impl Spirv {
    /// The module as little-endian bytes.
    pub fn bytes(&self) -> Vec<u8> {
        self.words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}

/// The members of the push constant block that a module reads, by member index, sorted.
///
/// Member `i` below [`Layout::ROOT_VIEW_SLOTS`] is the address of root view slot `i`; member
/// `ROOT_VIEW_SLOTS + w` is user data word `w` of the stage's group. Only direct access chains with constant
/// indices count; a module that loads the whole block (none seen) would report an empty list.
pub fn push_constant_members(words: &[u32]) -> Vec<u32> {
    use std::collections::{BTreeMap, BTreeSet};
    const OP_CONSTANT: u32 = 43;
    const OP_VARIABLE: u32 = 59;
    const OP_ACCESS_CHAIN: u32 = 65;
    const OP_IN_BOUNDS_ACCESS_CHAIN: u32 = 66;
    const PUSH_CONSTANT: u32 = 9;
    let mut constants: BTreeMap<u32, u32> = BTreeMap::new();
    let mut push_var = None;
    let mut found = BTreeSet::new();
    let mut i = 5;
    while i < words.len() {
        let op = words[i] & 0xffff;
        let n = (words[i] >> 16) as usize;
        if n == 0 || i + n > words.len() {
            break;
        }
        let ins = &words[i..i + n];
        match op {
            OP_CONSTANT if n >= 4 => {
                constants.insert(ins[2], ins[3]);
            }
            OP_VARIABLE if n >= 4 && ins[3] == PUSH_CONSTANT => push_var = Some(ins[2]),
            OP_ACCESS_CHAIN | OP_IN_BOUNDS_ACCESS_CHAIN if n >= 5 && Some(ins[3]) == push_var => {
                if let Some(&m) = constants.get(&ins[4]) {
                    found.insert(m);
                }
            }
            _ => {}
        }
        i += n;
    }
    found.into_iter().collect()
}

/// A converter from DXIL containers to SPIR-V.
pub trait DxilToSpirv {
    /// Converts one shader.
    fn convert(&self, dxil: &Dxil) -> Result<Spirv, SpirvError>;

    /// A name with the library version for logs and cache keys, such as `"dxil-spirv 2.79.0"`.
    fn name(&self) -> String;
}

/// The backend of a build without feature `dxil-spirv`: every conversion fails with
/// [`SpirvError::NotLinked`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Unlinked;

impl DxilToSpirv for Unlinked {
    fn convert(&self, _dxil: &Dxil) -> Result<Spirv, SpirvError> {
        Err(SpirvError::NotLinked)
    }

    fn name(&self) -> String {
        "none (dxil-spirv is not linked)".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlinked_says_so() {
        let shader = victory_shader::emit::HostShader {
            stage: victory_shader::HwStage::Ps,
            dxil: vec![],
            user_data: vec![],
            samplers: vec![],
            static_samplers: vec![],
            root_cbvs: vec![],
            root_srvs: vec![],
            root_uavs: vec![],
            root_indexed_views: vec![],
        };
        let e = Unlinked.convert(&Dxil { shader }).unwrap_err();
        assert_eq!(e.to_string(), "dxil-spirv is not linked in this build");
    }
}
