//! VIctory's "renderer port 2" (`VICTORY_PORT_DESCRIPTORS=1`) patched the title's stores of
//! descriptor records and marked their slots for its host GPU layer. Off here: `on()` is false, so
//! the launcher's patch (`apps/victory/src/run.rs:174`) is skipped and `import` is the identity.

pub fn on() -> bool {
    false
}

/// Unused while [`on`] is false.
pub fn marks_address() -> usize {
    0
}

/// Unused while [`on`] is false.
pub fn hooked(_base: usize, _size: usize, _patched: usize) {}

pub fn import(_name: &str, address: usize) -> usize {
    address
}
