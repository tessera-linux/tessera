//! How much of a buffer a root view stages (live copy stage) and binds.
//!
//! A root view (a root CBV, SRV or UAV set by GPU virtual address) has no length. The shader reads it through a buffer
//! device address (`Declared::BufferDeviceAddress`, `tessera-shaders/src/dxil_spirv.rs`), so Vulkan has no binding range
//! either: what a read finds is whatever the pool pages at that address hold. The window below is therefore what is
//! staged and bound; a read past it sees pool pages that were never copied (zero, or stale from an earlier window).
//!
//! Per kind:
//! - CBV: at most 64 KiB, the D3D12 limit of a constant buffer view (4096 vectors of 16 bytes). Reads past it are out of
//!   bounds in D3D12 too. Default on; `TESSERA_ROOT_CBV_FULL=1` returns to the rest of the buffer.
//! - SRV: the rest of the buffer. The old codebase also stages the rest of the buffer for an SRV (a 1 MiB cap there left mesh
//!   vertex streams stale, `victory-gpu/src/draw.rs` `root_view`). `TESSERA_ROOT_SRV_MB=n` caps it (off).
//! - UAV: the rest of the buffer. The old codebase uses 64 KiB for everything that is not an SRV. `TESSERA_ROOT_UAV_KB=n`
//!   caps it (off).
//! - Unknown kind (the shader does not name the slot, or two stages use it as different kinds): the rest of the buffer.

use crate::sites::Site;

/// What a root view slot is used as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Constant buffer view.
    Cbv,
    /// Shader resource view of a buffer.
    Srv,
    /// Unordered access view of a buffer.
    Uav,
    /// Not known, or used as more than one kind.
    Unknown,
}

/// The D3D12 limit of a constant buffer view.
pub const CBV_MAX_BYTES: u64 = 65536;

/// The kind of a slot, from the masks of the root parameters a pipeline's shaders name as CBV, SRV and UAV.
pub fn kind_of(slot: u32, cbv: u32, srv: u32, uav: u32) -> Kind {
    let bit = 1u32.checked_shl(slot).unwrap_or(0);
    match (cbv & bit != 0, srv & bit != 0, uav & bit != 0) {
        (true, false, false) => Kind::Cbv,
        (false, true, false) => Kind::Srv,
        (false, false, true) => Kind::Uav,
        _ => Kind::Unknown,
    }
}

/// The counter site of a kind.
pub fn site(kind: Kind) -> Site {
    match kind {
        Kind::Cbv => Site::RootCbv,
        Kind::Srv => Site::RootSrv,
        Kind::Uav => Site::RootUav,
        Kind::Unknown => Site::RootView,
    }
}

/// The caps in force (read once from the environment).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Cap a CBV at [`CBV_MAX_BYTES`].
    pub cbv: bool,
    /// Cap of an SRV in bytes (`u64::MAX`: none).
    pub srv: u64,
    /// Cap of a UAV in bytes (`u64::MAX`: none).
    pub uav: u64,
}

impl Caps {
    /// The defaults: only the CBV cap, which D3D12 gives.
    pub const DEFAULT: Caps = Caps { cbv: true, srv: u64::MAX, uav: u64::MAX };

    /// From `TESSERA_ROOT_CBV_FULL`, `TESSERA_ROOT_SRV_MB`, `TESSERA_ROOT_UAV_KB`.
    pub fn from_env() -> Caps {
        let num = |k: &str, unit: u64| std::env::var(k).ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n > 0).map_or(u64::MAX, |n| n.saturating_mul(unit));
        Caps { cbv: std::env::var_os("TESSERA_ROOT_CBV_FULL").is_none(), srv: num("TESSERA_ROOT_SRV_MB", 1 << 20), uav: num("TESSERA_ROOT_UAV_KB", 1 << 10) }
    }

    /// The caps of this process.
    pub fn get() -> Caps {
        static C: std::sync::OnceLock<Caps> = std::sync::OnceLock::new();
        *C.get_or_init(Caps::from_env)
    }

    /// The bytes to stage and bind for a root view of `kind` with `rest` bytes left in its buffer from the view's address.
    // shortcut: the SRV and UAV caps (off by default) assume the shader reads no further than the cap; a read past it sees
    // pool pages that were not copied (zero or stale).
    pub fn window(&self, kind: Kind, rest: u64) -> u64 {
        let rest = rest.max(1);
        match kind {
            Kind::Cbv if self.cbv => rest.min(CBV_MAX_BYTES),
            Kind::Srv => rest.min(self.srv),
            Kind::Uav => rest.min(self.uav),
            _ => rest,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_from_masks() {
        assert_eq!(kind_of(0, 1, 0, 0), Kind::Cbv);
        assert_eq!(kind_of(1, 0, 2, 0), Kind::Srv);
        assert_eq!(kind_of(2, 0, 0, 4), Kind::Uav);
        assert_eq!(kind_of(3, 0b1000, 0b1000, 0), Kind::Unknown);
        assert_eq!(kind_of(5, 0b1, 0, 0), Kind::Unknown);
        assert_eq!(kind_of(40, 1, 1, 1), Kind::Unknown);
    }

    #[test]
    fn cbv_is_capped_at_64_kib_and_by_the_buffer() {
        let c = Caps::DEFAULT;
        assert_eq!(c.window(Kind::Cbv, 174 << 20), 65536);
        assert_eq!(c.window(Kind::Cbv, 256), 256);
        assert_eq!(c.window(Kind::Cbv, 0), 1);
        assert_eq!(Caps { cbv: false, ..c }.window(Kind::Cbv, 174 << 20), 174 << 20);
    }

    #[test]
    fn srv_uav_and_unknown_keep_the_rest_unless_capped() {
        let c = Caps::DEFAULT;
        for k in [Kind::Srv, Kind::Uav, Kind::Unknown] {
            assert_eq!(c.window(k, 174 << 20), 174 << 20);
        }
        let c = Caps { srv: 1 << 20, uav: 64 << 10, ..c };
        assert_eq!(c.window(Kind::Srv, 174 << 20), 1 << 20);
        assert_eq!(c.window(Kind::Srv, 4096), 4096);
        assert_eq!(c.window(Kind::Uav, 174 << 20), 65536);
        assert_eq!(c.window(Kind::Unknown, 174 << 20), 174 << 20);
    }

    #[test]
    fn a_cbv_window_from_an_unaligned_address_spans_at_most_two_slots() {
        let (a, w) = (0x8f7f270u64, Caps::DEFAULT.window(Kind::Cbv, 174 << 20));
        assert_eq!((a + w - 1) / 65536 - a / 65536, 1);
    }
}
