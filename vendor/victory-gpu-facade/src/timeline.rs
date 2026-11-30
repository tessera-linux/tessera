//! VIctory's timeline (`VICTORY_TIMELINE`, diagnostics builds) recorded spans of the title's calls and wrapped what threads wait
//! with. Here the spans are the shim's wait-and-time ledger's (`tessera_shim::ledger`, docs/research/28-frame-brake.md): the same
//! names the HLE passes (`"streaming: a request"`, `"the title's DirectStorage Submit"`, `"the title's XMemMapPhysicalPages"` are
//! all the HLE marks), summed per thread and reported in the ledger line every 60 presents under "HLE spans". Imports are wrapped
//! by [`crate::waits`] (the title's kernel32 waits), which `titlewrite::import` does as well, so that it works in builds without
//! the `diagnostics` feature too.

/// A span of ours: from where it is made until it is dropped. The ledger records it when it ends.
pub struct Span(tessera_shim::ledger::SpanGuard);

impl Span {
    /// The span ends here and another begins.
    #[inline]
    pub fn next(&mut self, name: &'static str) {
        self.0.next(name);
    }

    /// The span ends here.
    #[inline]
    pub fn end(self) {}
}

/// A span named `name`.
#[inline]
pub fn span(name: &'static str) -> Span {
    Span(tessera_shim::ledger::span(name))
}

/// What the title's import `name` is bound to: our timing wrapper for the kernel32 waits, else `address`.
pub fn import(name: &str, address: usize) -> usize {
    crate::waits::wrap(name, address)
}
