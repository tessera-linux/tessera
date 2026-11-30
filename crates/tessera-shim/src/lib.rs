//! Portable D3D12.X object tables and call recording for the Windows shim.

// The function signatures belong to the console ABI.
#![allow(clippy::too_many_arguments)]

pub mod backend;
mod bop_cache;
#[cfg(windows)]
mod bottom_store;
mod completion;
mod definitions;
pub mod device;
mod diag;
mod fence_registry;
mod dxgi;
mod frame;
pub mod hooks;
pub mod ledger;
mod list;
mod log;
mod object;
pub mod pool_link;
mod pipelines;
mod queue;
mod view_dedup;
mod view_inline;
mod watch_probe;
mod resources;
pub mod root;
pub mod signals;
pub mod unix;
pub mod window;

pub use device::{D3D12ConfigureVirtualMemoryX, D3D12XboxCreateDevice, IID_ID3D12Device};
pub use hooks::set_logger;
pub use object::{
    E_NOTIMPL, HRESULT, Iid, Object, ObjectHeader, SlotInfo, TABLE_SLOTS, interfaces,
};
pub use root::{
    D3D12CreateRootSignatureDeserializer, D3D12SerializeRootSignature,
    D3D12SerializeVersionedRootSignature,
};

#[cfg(test)]
mod tests;
