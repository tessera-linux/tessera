//! Dry-run analysis of indirect arguments (`docs/research/12` section 2): which argument ranges the replay's
//! own passes can write before the draw (those need the GPU clamp), which are title data (read and decoded
//! here, bounded by `indirect::clamp`), and what the title data holds.

use super::{Dry, Ls};
use crate::indirect::{Kind, Verdict as Bound, WrittenSet, clamp};
use std::collections::BTreeMap;

/// State of the analysis.
#[derive(Default)]
pub(super) struct IndState {
    /// Buffer resources created with the unordered-access flag.
    pub uav_res: WrittenSet,
    /// Buffer ranges of unordered-access views seen in synced heaps.
    pub uav_desc: WrittenSet,
    /// Buffers named by a root unordered-access view.
    pub uav_root: WrittenSet,
    /// Destinations of copies and fills.
    pub copied: WrittenSet,
    /// Largest value seen per named field of the CPU-readable arguments.
    pub max: BTreeMap<String, u64>,
    /// Sum of the budget cost of the CPU-readable records, per execute.
    pub cost_by_execute: BTreeMap<u64, u64>,
    /// Records by argument type and execute.
    pub records: u64,
}

impl IndState {
    /// Why a range may be written by the GPU before an indirect command reads it ("" when nothing can).
    pub fn why_written(&self, a: u64, len: u64) -> &'static str {
        if self.copied.overlaps(a, len) {
            "copy or fill destination"
        } else if self.uav_root.overlaps(a, len) {
            "root unordered-access view"
        } else if self.uav_res.overlaps(a, len) {
            "buffer created with the unordered-access flag"
        } else if self.uav_desc.overlaps(a, len) {
            "unordered-access view in a heap"
        } else {
            ""
        }
    }

    fn note_max(&mut self, key: &str, v: u64) {
        let e = self.max.entry(key.to_string()).or_default();
        *e = (*e).max(v);
    }
}

fn bucket(v: u64) -> &'static str {
    match v {
        0 => "0",
        1 => "1",
        2..=16 => "2..16",
        17..=1024 => "17..1024",
        1025..=65_535 => "1025..65535",
        65_536..=1_048_576 => "65536..2^20",
        1_048_577..=8_388_607 => "2^20..2^23",
        _ => ">= 2^23",
    }
}

impl Dry {
    /// Classifies the argument range of one `ExecuteIndirect` of frame 1 and decodes it when no replay pass can write it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn indirect_args(&mut self, at: &str, ty: u32, ls: &Ls, addr: u64, span: u64, stride: u32, max: u32, counted: bool) {
        if self.frame != 0 {
            return;
        }
        let Some(kind) = Kind::from_type(ty) else { return };
        let name = format!("type {ty}");
        let why = self.ind.why_written(addr, span);
        let class = if why.is_empty() { "CPU-only".to_string() } else { format!("GPU-writable ({why})") };
        self.tally("indirect arguments: who can write the range first", format!("{name} | {class}"));
        let mem = self.mem.range(addr, span);
        self.tally("indirect arguments: page state of the range", format!("{} | {}", if why.is_empty() { "CPU-only" } else { "GPU-writable" }, mem.label()));
        if stride < kind.min_stride() || !stride.is_multiple_of(4) {
            self.tally("indirect arguments: stride", format!("{name}: stride {stride} below the record minimum {} or not a multiple of 4 (not run)", kind.min_stride()));
            self.case("indirect: stride too small or unaligned", at.into(), String::new(), name.clone(), stride.to_string(), format!(">= {}, multiple of 4", kind.min_stride()));
            return;
        }
        if counted || max > crate::indirect::CPU_MAX_RECORDS {
            self.tally("indirect arguments: route", format!("{name}: GPU clamp (count buffer or more than {} records)", crate::indirect::CPU_MAX_RECORDS));
            return;
        }
        if !why.is_empty() {
            self.tally("indirect arguments: route", format!("{name}: GPU clamp"));
            return;
        }
        self.tally("indirect arguments: route", format!("{name}: CPU clamp, direct commands"));
        let mut bytes = vec![0u8; span as usize];
        self.mem.for_each_part(addr, span, |off, len, b| {
            if let Some(b) = b {
                bytes[off as usize..(off + len) as usize].copy_from_slice(b);
            }
        });
        let word = |r: usize, i: usize| -> u32 {
            let at = r * stride as usize + 4 * i;
            u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap_or([0; 4]))
        };
        for r in 0..max as usize {
            self.ind.records += 1;
            let w = [word(r, 0), word(r, 1), if kind == Kind::DrawIndexed { 0 } else { word(r, 2) }];
            let b = clamp(kind, w);
            let label = match kind {
                Kind::Draw => "draw (vertices, instances)",
                Kind::DrawIndexed => "indexed draw (indices, instances)",
                Kind::Dispatch => "dispatch (x, y, z)",
                Kind::Mesh => "mesh dispatch (x, y, z)",
            };
            self.tally("indirect CPU arguments: bounding", format!("{label}: {}", match b.verdict {
                Bound::Kept => "kept",
                Bound::Shortened => "instances shortened",
                Bound::Emptied => "EMPTIED (out of range)",
            }));
            if b.verdict == Bound::Emptied {
                self.case("indirect: CPU argument out of range (emptied by the clamp)", at.into(), String::new(), label.into(), format!("{:?}", w), "see indirect.rs limits".into());
            }
            let exec = self.exec_no;
            *self.ind.cost_by_execute.entry(exec).or_default() += b.cost;
            match kind {
                Kind::Draw | Kind::DrawIndexed => {
                    self.tally("indirect CPU arguments: elements per instance", bucket(u64::from(w[0])).to_string());
                    self.tally("indirect CPU arguments: instances", bucket(u64::from(w[1])).to_string());
                    self.ind.note_max("draw/indexed: elements per instance", u64::from(w[0]));
                    self.ind.note_max("draw/indexed: instances", u64::from(w[1]));
                    self.ind.note_max("draw/indexed: elements x instances", u64::from(w[0]) * u64::from(w[1]));
                    if kind == Kind::DrawIndexed
                        && let Some((size, isz)) = ls.index_view
                    {
                        let end = (u64::from(word(r, 2)) + u64::from(w[0])) * isz;
                        if end > size {
                            self.tally("indirect CPU arguments: indexed draw reads past the bound index buffer", "yes".to_string());
                        }
                    }
                }
                Kind::Dispatch | Kind::Mesh => {
                    let (cx, cyz, k) = if kind == Kind::Dispatch {
                        ("indirect CPU arguments: dispatch groups x", "indirect CPU arguments: dispatch groups y and z", "dispatch")
                    } else {
                        ("indirect CPU arguments: mesh groups x", "indirect CPU arguments: mesh groups y and z", "mesh")
                    };
                    self.tally(cx, bucket(u64::from(w[0])).to_string());
                    self.tally(cyz, format!("y {} z {}", bucket(u64::from(w[1])), bucket(u64::from(w[2]))));
                    self.ind.note_max(&format!("{k}: groups x"), u64::from(w[0]));
                    self.ind.note_max(&format!("{k}: groups y"), u64::from(w[1]));
                    self.ind.note_max(&format!("{k}: groups z"), u64::from(w[2]));
                    self.ind.note_max(&format!("{k}: groups total"), u64::from(w[0]) * u64::from(w[1]) * u64::from(w[2]));
                }
            }
        }
    }

    /// The summary lines of the analysis.
    pub(super) fn indirect_summary(&mut self) {
        self.line(String::new());
        self.line("== indirect CPU arguments: largest values (frame 1, title data read at translation time) ==".into());
        let rows: Vec<String> = self.ind.max.iter().map(|(k, v)| format!("{v:>14}  {k}")).collect();
        for r in rows {
            self.line(r);
        }
        self.line(format!("records decoded: {}", self.ind.records));
        let costs: Vec<String> = self.ind.cost_by_execute.iter().map(|(e, c)| format!("execute {e}: {c}")).collect();
        self.line(format!("budget cost of the CPU-readable records per execute (work units; limit {}): {}", crate::indirect::budget_limit(), costs.join(", ")));
        self.line(format!(
            "writable sets at the end: flagged buffers {} ranges, unordered views in heaps {}, root unordered views {}, copy and fill destinations {}",
            self.ind.uav_res.len(),
            self.ind.uav_desc.len(),
            self.ind.uav_root.len(),
            self.ind.copied.len()
        ));
    }
}
