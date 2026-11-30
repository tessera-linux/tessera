//! Root-signature serialization: the shim's (it calls the host `d3d12.dll`'s exports, as VIctory
//! did).

pub use tessera_shim::root::{create_deserializer, serialize, serialize_versioned};
