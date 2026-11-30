//! The shim's one output channel. The host program names a line sink with [`set_logger`] (VIctory's
//! logger); until it does, lines go to standard error.

#[cfg(test)]
use std::sync::Mutex;

use crate::ledger::{LockId, Tracked};

static LOGGER: Tracked<Option<fn(&str)>> = Tracked::new(LockId::Logger, None);

/// Sends every line the shim writes (one line per call, no trailing newline) to `logger`. The
/// last call wins. The logger may be called from any thread, including the title's own.
pub fn set_logger(logger: fn(&str)) {
    *LOGGER.lock() = Some(logger);
}

pub(crate) fn emit(line: &str) {
    #[cfg(test)]
    captured().lock().unwrap_or_else(|e| e.into_inner()).push(line.to_owned());
    // The lock is not held while the logger runs, so a logger may call back into the shim.
    let logger = *LOGGER.lock();
    match logger {
        Some(logger) => logger(line),
        None => eprintln!("{line}"),
    }
}

/// Formats and writes one line.
macro_rules! shim_log {
    ($($arg:tt)*) => { $crate::log::emit(&format!($($arg)*)) };
}
pub(crate) use shim_log;

/// Every line written in this test process.
#[cfg(test)]
pub(crate) fn captured() -> &'static Mutex<Vec<String>> {
    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    &LINES
}
