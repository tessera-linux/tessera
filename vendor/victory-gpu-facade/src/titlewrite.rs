//! VIctory's `titlewrite` wrapped the title's imports of `memcpy`, `memmove` and `memset` so that
//! copies into guarded title memory were noticed (`titlewrite.rs:96`: `import` returned its own
//! routine when the layer was on, else the address it was given). Nothing guards title memory
//! here, so those three are returned unchanged, which is what VIctory did with the layer off.
//!
//! The HLE calls this for every named import of a Windows build whatever its features, so it is also where the title's
//! kernel32 waits are wrapped for the ledger (`crate::waits`, switch `TESSERA_WAIT_LEDGER=0` leaves them alone).

pub fn import(name: &str, address: usize) -> usize {
    crate::waits::wrap(name, address)
}
