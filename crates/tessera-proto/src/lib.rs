//! Layouts that both sides of tessera agree on: the Windows-side shim writes them, the Linux-side
//! renderer reads them. The core is `no_std`, has no dependencies and holds no logic beyond
//! encoding and decoding. The `std` feature adds the trace reader and checker (and a file sink).
//!
//! Architecture sections: 4 (crates), 5.1 (pages), 6.1 and 6.2 (records and hand-off), 7 (trace).
//! The trace format is specified in `docs/trace-format.md`.
//!
//! - [`page`]: the 64 KiB page, its index and its class.
//! - [`object`]: object ids with a kind tag.
//! - [`record`]: the record header, the [`record::Opcode`] list, the writer and the reader of words.
//! - [`pack`]: how arguments are packed into words.
//! - [`calls`], [`queue`], [`memory`], [`create`], [`views`]: typed argument layouts, one struct per
//!   opcode, and [`any`], all of them in one enum.
//! - [`trace`], [`chunk`], [`writer`], [`crc`]: the file header, chunk framing, the no-allocation
//!   writer and the checksum.
//! - [`native`]: the argument blocks of the Wine unix-library entries.
//! - `reader`, `scan` (feature `std`): reading and checking a trace file.
#![no_std]

#[cfg(any(test, feature = "std"))]
extern crate std;

pub mod any;
pub mod calls;
pub mod chunk;
pub mod crc;
pub mod create;
pub mod memory;
pub mod native;
pub mod object;
pub mod pack;
pub mod page;
pub mod queue;
pub mod record;
pub mod trace;
pub mod views;
pub mod writer;

#[cfg(feature = "std")]
pub mod reader;
#[cfg(feature = "std")]
pub mod scan;
#[cfg(feature = "std")]
pub mod synth;

pub use object::{ObjectId, ObjectKind};
pub use page::{PAGE_SIZE, PageClass, PageIndex};
pub use record::{Opcode, Record, RecordHeader, RecordReader, RecordWriter};
