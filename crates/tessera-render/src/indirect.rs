//! Indirect arguments, bounded before the GPU reads them (`docs/research/12`).
//!
//! `ExecuteIndirect` hands the GPU argument records the title (or an earlier GPU pass of the same frame)
//! wrote. A record of four billion vertices, or a dispatch of 2^32 groups, keeps the card busy until the
//! kernel resets it (the 2026-11-28 17:14-17:32 incident shows this machine's reset path). Two ways to
//! bound a record, chosen per command:
//!
//! - **CPU**: when nothing in the replay can write the argument range before the draw (no buffer with an
//!   unordered-access view or flag over it, no copy or fill into it, no root UAV on it: [`WrittenSet`]), the
//!   records are read from title memory at translation time ([`crate::world::World::read_lenient`]), bounded by
//!   [`clamp`], and issued as direct draws or dispatches. The GPU never reads the title's argument bytes.
//! - **GPU**: otherwise a compute pass ([`ClampKit`], `shaders/indirect_clamp.comp`) copies the records into a
//!   scratch buffer with the same bounds, and the indirect command reads the scratch buffer. It also applies
//!   a count buffer's count and a per-submission work budget.
//!
//! The limits are in this module's constants and the shader's (a unit test compares them). They cut
//! legitimate work beyond them; raise them if a title needs more.
//!
//! Argument type 105 (the console's single-pass dispatch, `docs/research/12` section 3) is a dispatch of
//! three group counts, stride 12, like type 2.

use ash::vk;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

/// A draw record whose vertices or indices per instance reach this runs empty (a slot the title has not
/// filled; VIctory `indirect.rs` `MOST_DRAW`).
pub const MAX_ELEMENTS_PER_INSTANCE: u32 = 1 << 23;
/// Vertex instances (count times instances) one record may draw; instances are cut to fit.
pub const MAX_VERTEX_INSTANCES: u32 = 1 << 26;
/// Groups in X of one dispatch (the title's tile lists reach 115,200: VIctory `indirect.rs` `widest`).
pub const MAX_GROUPS_X: u32 = 1 << 20;
/// Groups in Y and Z of one dispatch or mesh dispatch (the Vulkan minimum for `maxComputeWorkGroupCount`).
pub const MAX_GROUPS_YZ: u32 = 65_535;
/// Groups of one dispatch in all.
pub const MAX_GROUPS_TOTAL: u32 = 1 << 20;
/// Groups in X of one mesh dispatch.
pub const MAX_MESH_X: u32 = 65_535;
/// Groups of one mesh dispatch in all.
pub const MAX_MESH_TOTAL: u32 = 1 << 20;
/// Work units a dispatch group costs in the budget.
pub const COST_PER_DISPATCH_GROUP: u32 = 64;
/// Work units a mesh group costs in the budget.
pub const COST_PER_MESH_GROUP: u32 = 128;
/// Default work budget of one submission, as a power of two (`TESSERA_INDIRECT_BUDGET_LOG2`). VIctory uses 2^27 for
/// a 16 ms frame; a replay submission is one `Execute` of the title (guess: the same order), so 2^29 leaves four times
/// the headroom. The number is a guess, not measured on this card.
pub const BUDGET_DEFAULT_LOG2: u32 = 29;

/// Records past this many without a count buffer go to the GPU path (the CPU path issues one direct command each).
pub const CPU_MAX_RECORDS: u32 = 64;

/// What a record of each argument type is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Type 0: vertices per instance, instances, first vertex, first instance (stride at least 16).
    Draw,
    /// Type 1: indices per instance, instances, first index, base vertex, first instance (stride at least 20).
    DrawIndexed,
    /// Type 2, and the console's type 105: three group counts (stride at least 12).
    Dispatch,
    /// Type 10: three group counts of a mesh dispatch (stride at least 12).
    Mesh,
}

impl Kind {
    /// The kind of a command signature argument type word, `None` for types this build does not run.
    pub fn from_type(t: u32) -> Option<Kind> {
        match t {
            0 => Some(Kind::Draw),
            1 => Some(Kind::DrawIndexed),
            2 | 105 => Some(Kind::Dispatch),
            10 => Some(Kind::Mesh),
            _ => None,
        }
    }

    /// The smallest record in bytes.
    pub fn min_stride(self) -> u32 {
        match self {
            Kind::Draw => 16,
            Kind::DrawIndexed => 20,
            Kind::Dispatch | Kind::Mesh => 12,
        }
    }

    /// The shader's `kind` push constant.
    pub fn code(self) -> u32 {
        match self {
            Kind::Draw => 0,
            Kind::DrawIndexed => 1,
            Kind::Dispatch => 2,
            Kind::Mesh => 10,
        }
    }

    /// True for the kinds that draw (inside a render pass).
    pub fn is_draw(self) -> bool {
        matches!(self, Kind::Draw | Kind::DrawIndexed | Kind::Mesh)
    }
}

/// What bounding one record did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Within every limit; the record runs as written.
    Kept,
    /// The instance count was cut so that count times instances fits.
    Shortened,
    /// Out of range: the record runs empty.
    Emptied,
}

/// A bounded record: the first three words (a draw's count and instances, or the group counts) and the cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounded {
    /// The words after bounding: draws use `[count, instances, 0]`, dispatches `[x, y, z]`.
    pub words: [u32; 3],
    /// Work units for the budget.
    pub cost: u64,
    /// What happened.
    pub verdict: Verdict,
}

/// Bounds one record of `kind` whose first words are `w` (a draw uses `w[0]` and `w[1]`).
pub fn clamp(kind: Kind, w: [u32; 3]) -> Bounded {
    let empty = Bounded { words: [0; 3], cost: 0, verdict: Verdict::Emptied };
    match kind {
        Kind::Draw | Kind::DrawIndexed => {
            let [count, mut instances, _] = w;
            if count >= MAX_ELEMENTS_PER_INSTANCE {
                return empty;
            }
            let most = MAX_VERTEX_INSTANCES / count.max(1);
            let mut verdict = Verdict::Kept;
            if instances > most {
                instances = most;
                verdict = Verdict::Shortened;
            }
            Bounded { words: [count, instances, 0], cost: u64::from(count) * u64::from(instances), verdict }
        }
        Kind::Dispatch => {
            let [x, y, z] = w;
            if x > MAX_GROUPS_X || y > MAX_GROUPS_YZ || z > MAX_GROUPS_YZ {
                return empty;
            }
            let total = u64::from(x) * u64::from(y) * u64::from(z);
            if total > u64::from(MAX_GROUPS_TOTAL) {
                return empty;
            }
            Bounded { words: w, cost: total * u64::from(COST_PER_DISPATCH_GROUP), verdict: Verdict::Kept }
        }
        Kind::Mesh => {
            let [x, y, z] = w;
            if x > MAX_MESH_X || y > MAX_GROUPS_YZ || z > MAX_GROUPS_YZ {
                return empty;
            }
            let total = u64::from(x) * u64::from(y) * u64::from(z);
            if total > u64::from(MAX_MESH_TOTAL) {
                return empty;
            }
            Bounded { words: w, cost: total * u64::from(COST_PER_MESH_GROUP), verdict: Verdict::Kept }
        }
    }
}

/// The budget in work units: `TESSERA_INDIRECT_BUDGET_LOG2` or the default, at most 2^31.
pub fn budget_limit() -> u32 {
    static B: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *B.get_or_init(|| 1u32 << std::env::var("TESSERA_INDIRECT_BUDGET_LOG2").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(BUDGET_DEFAULT_LOG2).min(31))
}

/// How indirect commands are run (`TESSERA_INDIRECT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// CPU path where nothing can write the arguments first, GPU clamp otherwise (default).
    Auto,
    /// The GPU clamp for every command.
    Gpu,
    /// The CPU path wherever possible, and a command that needs the GPU clamp is dropped.
    Cpu,
    /// Every indirect command is dropped.
    Off,
    /// No clamp at all: the title's argument bytes are read by the GPU as they are. Only to measure the clamp's cost on a frame
    /// known to be good; refused unless `TESSERA_FORCE=1` (an unbounded record can hang the card).
    Raw,
}

impl Mode {
    /// The mode in force.
    pub fn get() -> Mode {
        static M: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
        *M.get_or_init(|| match std::env::var("TESSERA_INDIRECT").as_deref() {
            Ok("gpu") => Mode::Gpu,
            Ok("cpu") => Mode::Cpu,
            Ok("off") => Mode::Off,
            Ok("raw") => {
                if std::env::var_os("TESSERA_FORCE").is_some_and(|v| v == "1") {
                    Mode::Raw
                } else {
                    eprintln!("tessera: TESSERA_INDIRECT=raw runs the title's indirect arguments unbounded and can hang the card; refused without TESSERA_FORCE=1");
                    std::process::exit(2);
                }
            }
            _ => {
                if std::env::var_os("TESSERA_NO_INDIRECT").is_some() {
                    Mode::Off
                } else {
                    Mode::Auto
                }
            }
        })
    }
}

/// A set of address ranges: ranges the GPU may write.
#[derive(Default, Clone, Debug)]
pub struct WrittenSet {
    // start -> end, disjoint
    ranges: BTreeMap<u64, u64>,
}

impl WrittenSet {
    /// Adds `[start, start + len)`.
    pub fn add(&mut self, start: u64, len: u64) {
        if len == 0 {
            return;
        }
        let (mut s, mut e) = (start, start.saturating_add(len));
        let overlapping: Vec<u64> = self.ranges.range(..=e).rev().take_while(|&(_, &re)| re >= s).map(|(&rs, _)| rs).collect();
        for rs in overlapping {
            if let Some(re) = self.ranges.remove(&rs) {
                s = s.min(rs);
                e = e.max(re);
            }
        }
        self.ranges.insert(s, e);
    }

    /// True when `[start, start + len)` shares a byte with the set.
    pub fn overlaps(&self, start: u64, len: u64) -> bool {
        let e = start.saturating_add(len.max(1));
        self.ranges.range(..e).next_back().is_some_and(|(_, &re)| re > start)
    }

    /// Disjoint ranges held.
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
}

/// What the replay shares between recordings for indirect commands.
pub struct IndirectState {
    /// Ranges a copy, a fill or a root unordered-access view may write.
    pub written: RefCell<WrittenSet>,
    /// CPU path work charged in this submission.
    pub cpu_cost: Cell<u64>,
}

impl Default for IndirectState {
    fn default() -> Self {
        IndirectState { written: RefCell::new(WrittenSet::default()), cpu_cost: Cell::new(0) }
    }
}

impl IndirectState {
    /// Charges `cost` to the CPU path's budget; false when it does not fit (the record then runs empty).
    pub fn charge(&self, cost: u64) -> bool {
        let used = self.cpu_cost.get();
        if used.saturating_add(cost) > u64::from(budget_limit()) {
            return false;
        }
        self.cpu_cost.set(used + cost);
        true
    }
}

/// Counters of what the clamps did, per submission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClampCounts {
    /// Records the GPU pass looked at.
    pub looked_at: u32,
    /// Records emptied because the budget was spent.
    pub budget_emptied: u32,
    /// Records emptied as out of range.
    pub out_of_range: u32,
    /// Records whose instance count was cut.
    pub shortened: u32,
    /// Work units charged.
    pub work: u32,
}

/// Bytes of one table entry.
pub const ENTRY_BYTES: usize = 48;
/// Bytes of the entry table: 87,381 entries a submission.
const TABLE_BYTES: u64 = 4 << 20;

/// Bytes of the scratch ring the GPU pass writes bounded records into.
const SCRATCH_BYTES: u64 = 16 << 20;

/// The GPU pass: pipeline, the scratch ring for bounded records and the budget words.
pub struct ClampKit {
    /// The compute pipeline.
    pub pipeline: vk::Pipeline,
    /// The pipeline layout: no sets, a 16-byte compute push range (table address, budget address).
    pub layout: vk::PipelineLayout,
    scratch: crate::device::HostBuf,
    budget: crate::device::HostBuf,
    /// Entries (one per `ExecuteIndirect`) the GPU pass reads; written by the CPU while translating, so every entry of a
    /// submission stays distinct until the submission is done.
    table: crate::device::HostBuf,
    table_next: Cell<u64>,
    next: Cell<u64>,
    device: ash::Device,
}


impl ClampKit {
    /// Makes the pipeline and buffers.
    pub fn new(dev: &crate::device::RenderDevice) -> Result<ClampKit, String> {
        let words: &[u32] = &crate::indirect_spirv::WORDS;
        let d = dev.dev();
        let usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::INDIRECT_BUFFER;
        let scratch = dev.host_buffer(SCRATCH_BYTES, usage).map_err(|e| e.to_string())?;
        let budget = dev.host_buffer(256, vk::BufferUsageFlags::STORAGE_BUFFER).map_err(|e| e.to_string())?;
        scratch.bytes_mut_unchecked().fill(0);
        budget.bytes_mut_unchecked().fill(0);
        let table = dev.host_buffer(TABLE_BYTES, vk::BufferUsageFlags::STORAGE_BUFFER).map_err(|e| e.to_string())?;
        table.bytes_mut_unchecked().fill(0);
        let range = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).offset(0).size(16)];
        let lci = vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&range);
        // SAFETY: plain creation; destroyed in `Drop`.
        let layout = unsafe { d.create_pipeline_layout(&lci, None) }.map_err(|e| format!("indirect clamp: vkCreatePipelineLayout: {e}"))?;
        let ci = vk::ShaderModuleCreateInfo::default().code(words);
        // SAFETY: `ci` points at `words`, which live through the call; the module is destroyed below.
        let module = unsafe { d.create_shader_module(&ci, None) }.map_err(|e| format!("indirect clamp: vkCreateShaderModule: {e}"))?;
        let name = c"main";
        let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(name);
        let pci = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout);
        // SAFETY: `pci` points at live handles and a static name.
        let r = unsafe { d.create_compute_pipelines(vk::PipelineCache::null(), &[pci], None) };
        // SAFETY: pipeline creation has returned.
        unsafe { d.destroy_shader_module(module, None) };
        let pipeline = r.map_err(|(_, e)| format!("indirect clamp: vkCreateComputePipelines: {e}"))?[0];
        Ok(ClampKit { pipeline, layout, scratch, budget, table, table_next: Cell::new(0), next: Cell::new(0), device: d.clone() })
    }

    /// Clears the budget for a new submission and sets its limit. The GPU must be idle.
    pub fn begin_submission(&self) {
        let b = self.budget.bytes_mut_unchecked();
        b.fill(0);
        b[20..24].copy_from_slice(&budget_limit().to_le_bytes());
        self.next.set(0);
        self.table_next.set(0);
    }

    /// Clears the budget words only (a repeat of a finished submission, `TESSERA_REPEAT_FRAME`); the ring and the entry table stay as the
    /// submission left them, which its command buffers refer to. The GPU must be idle.
    pub fn reset_budget(&self) {
        let b = self.budget.bytes_mut_unchecked();
        b.fill(0);
        b[20..24].copy_from_slice(&budget_limit().to_le_bytes());
    }

    /// What the GPU pass did in the submission that has completed.
    pub fn counts(&self) -> ClampCounts {
        let w = |i: usize| u32::from_le_bytes(self.budget.bytes()[4 * i..4 * i + 4].try_into().unwrap_or([0; 4]));
        ClampCounts { work: w(0), budget_emptied: w(1), out_of_range: w(2), shortened: w(3), looked_at: w(4) }
    }

    /// Where a bounded copy of `bytes` bytes goes: device address, buffer, offset. `None` when it cannot fit the ring.
    pub fn take(&self, bytes: u64) -> Option<(u64, vk::Buffer, u64)> {
        let bytes = bytes.next_multiple_of(256);
        if bytes > SCRATCH_BYTES {
            return None;
        }
        let mut at = self.next.get();
        if at + bytes > SCRATCH_BYTES {
            // A wrap is safe: every clamp is preceded by a barrier that waits for the draws that read the ring.
            at = 0;
        }
        self.next.set(at + bytes);
        Some((self.scratch.address + at, self.scratch.buffer, at))
    }

    /// Like [`take`](Self::take) but never wraps: `None` when the rest of the ring is too small. For the records of a batch, whose
    /// outputs must all stay valid until the batch's commands have read them.
    pub fn take_nowrap(&self, bytes: u64) -> Option<(u64, vk::Buffer, u64)> {
        let bytes = bytes.next_multiple_of(256);
        let at = self.next.get();
        if at + bytes > SCRATCH_BYTES {
            return None;
        }
        self.next.set(at + bytes);
        Some((self.scratch.address + at, self.scratch.buffer, at))
    }

    /// Starts the ring over. The caller has put a barrier before the commands that use the new space, and no earlier output that is
    /// still to be read lies in the ring.
    pub fn wrap(&self) {
        self.next.set(0);
    }

    /// Copies `entries` (each [`ENTRY_BYTES`]) into the table and returns the device address of the first; `None` when the table is full.
    pub fn put_entries(&self, entries: &[[u8; ENTRY_BYTES]]) -> Option<u64> {
        let at = self.table_next.get();
        let bytes = entries.len() as u64 * ENTRY_BYTES as u64;
        if at + bytes > TABLE_BYTES {
            return None;
        }
        let t = self.table.bytes_mut_unchecked();
        for (k, e) in entries.iter().enumerate() {
            let o = at as usize + k * ENTRY_BYTES;
            t[o..o + ENTRY_BYTES].copy_from_slice(e);
        }
        self.table_next.set(at + bytes);
        Some(self.table.address + at)
    }

    /// The push block of one dispatch of the pass: the table address of its first entry and the budget words.
    pub fn push_block(table: u64, budget: u64) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0..8].copy_from_slice(&table.to_le_bytes());
        b[8..16].copy_from_slice(&budget.to_le_bytes());
        b
    }

    /// The device address of the budget words.
    pub fn budget_address(&self) -> u64 {
        self.budget.address
    }

    /// One table entry in the order the shader reads it (`shaders/indirect_clamp.comp`, struct `Cmd`).
    #[allow(clippy::too_many_arguments)]
    pub fn entry(src: u64, dst: u64, count: u64, kind: Kind, stride: u32, records: u32, has_count: bool) -> [u8; ENTRY_BYTES] {
        let mut b = [0u8; ENTRY_BYTES];
        b[0..8].copy_from_slice(&src.to_le_bytes());
        b[8..16].copy_from_slice(&dst.to_le_bytes());
        b[16..24].copy_from_slice(&count.to_le_bytes());
        b[32..36].copy_from_slice(&kind.code().to_le_bytes());
        b[36..40].copy_from_slice(&(stride / 4).to_le_bytes());
        b[40..44].copy_from_slice(&records.to_le_bytes());
        b[44..48].copy_from_slice(&u32::from(has_count).to_le_bytes());
        b
    }
}

impl Drop for ClampKit {
    fn drop(&mut self) {
        // The pipeline belongs to the device; the renderer waits for every submission before it drops this.
        // SAFETY: no submission uses the pipeline any more when the renderer is dropped.
        unsafe {
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.layout, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shader_source_has_the_same_limits() {
        let src = include_str!("../shaders/indirect_clamp.comp");
        let get = |name: &str| -> u32 {
            let line = src.lines().find(|l| l.contains(&format!("const uint {name} ="))).unwrap_or_else(|| panic!("{name} missing in the shader"));
            let v = line.split('=').nth(1).unwrap().trim().trim_end_matches(';').trim_end_matches('u');
            v.parse().unwrap()
        };
        assert_eq!(get("MAX_ELEMENTS"), MAX_ELEMENTS_PER_INSTANCE);
        assert_eq!(get("MAX_VERTEX_INSTANCES"), MAX_VERTEX_INSTANCES);
        assert_eq!(get("MAX_GROUPS_X"), MAX_GROUPS_X);
        assert_eq!(get("MAX_GROUPS_YZ"), MAX_GROUPS_YZ);
        assert_eq!(get("MAX_GROUPS_TOTAL"), MAX_GROUPS_TOTAL);
        assert_eq!(get("MAX_MESH_X"), MAX_MESH_X);
        assert_eq!(get("MAX_MESH_TOTAL"), MAX_MESH_TOTAL);
        assert_eq!(get("COST_PER_DISPATCH_GROUP"), COST_PER_DISPATCH_GROUP);
        assert_eq!(get("COST_PER_MESH_GROUP"), COST_PER_MESH_GROUP);
    }

    #[test]
    fn draws_are_bounded() {
        let k = clamp(Kind::Draw, [3, 1, 0]);
        assert_eq!((k.words, k.verdict, k.cost), ([3, 1, 0], Verdict::Kept, 3));
        assert_eq!(clamp(Kind::Draw, [MAX_ELEMENTS_PER_INSTANCE, 1, 0]).verdict, Verdict::Emptied);
        assert_eq!(clamp(Kind::DrawIndexed, [u32::MAX, u32::MAX, 0]).words, [0, 0, 0]);
        let k = clamp(Kind::Draw, [1 << 20, u32::MAX, 0]);
        assert_eq!((k.verdict, k.words[1]), (Verdict::Shortened, 64));
        assert!(k.cost <= u64::from(MAX_VERTEX_INSTANCES));
        // count 0 draws nothing and costs nothing, whatever the instances.
        let k = clamp(Kind::Draw, [0, u32::MAX, 0]);
        assert_eq!(k.cost, 0);
    }

    #[test]
    fn dispatches_are_bounded() {
        assert_eq!(clamp(Kind::Dispatch, [115_200, 1, 1]).verdict, Verdict::Kept);
        assert_eq!(clamp(Kind::Dispatch, [u32::MAX, 1, 1]).words, [0; 3]);
        assert_eq!(clamp(Kind::Dispatch, [1, 65_536, 1]).words, [0; 3]);
        // 1024 x 1024 x 2 = 2^21 groups is over the total.
        assert_eq!(clamp(Kind::Dispatch, [1024, 1024, 2]).words, [0; 3]);
        assert_eq!(clamp(Kind::Mesh, [65_536, 1, 1]).words, [0; 3]);
        assert_eq!(clamp(Kind::Mesh, [65_535, 1, 1]).words, [65_535, 1, 1]);
        assert_eq!(clamp(Kind::Mesh, [65_535, 65_535, 1]).words, [0; 3]);
    }

    #[test]
    fn written_set_merges_and_overlaps() {
        let mut s = WrittenSet::default();
        s.add(100, 50);
        s.add(140, 60);
        s.add(300, 10);
        assert_eq!(s.len(), 2);
        assert!(s.overlaps(100, 1) && s.overlaps(199, 1) && !s.overlaps(200, 50) && s.overlaps(250, 60) && !s.overlaps(0, 100));
        s.add(0, 1000);
        assert_eq!(s.len(), 1);
        assert!(s.overlaps(999, 1) && !s.overlaps(1000, 5));
    }

    #[test]
    fn types_map_to_kinds() {
        assert_eq!(Kind::from_type(105), Some(Kind::Dispatch));
        assert_eq!(Kind::from_type(2), Some(Kind::Dispatch));
        assert_eq!(Kind::from_type(3), None);
        assert_eq!(Kind::Mesh.min_stride(), 12);
    }

    #[test]
    fn the_entry_is_48_bytes_and_in_shader_order() {
        let b = ClampKit::entry(1, 2, 3, Kind::Mesh, 12, 7, true);
        assert_eq!(u64::from_le_bytes(b[0..8].try_into().unwrap()), 1);
        assert_eq!(u64::from_le_bytes(b[16..24].try_into().unwrap()), 3);
        assert_eq!((u32::from_le_bytes(b[32..36].try_into().unwrap()), u32::from_le_bytes(b[36..40].try_into().unwrap())), (10, 3));
        assert_eq!((u32::from_le_bytes(b[40..44].try_into().unwrap()), u32::from_le_bytes(b[44..48].try_into().unwrap())), (7, 1));
        let p = ClampKit::push_block(5, 6);
        assert_eq!(u64::from_le_bytes(p[8..16].try_into().unwrap()), 6);
    }
}
