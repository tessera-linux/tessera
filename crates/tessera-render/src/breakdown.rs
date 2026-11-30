//! Where the GPU time of a replayed frame goes (`docs/research/18-gpu-time-breakdown.md`), and the switches that isolate causes.
//!
//! Three debugging aids, none on by default:
//!
//! - `TESSERA_GPU_BREAKDOWN=1`: every render pass, every stretch of compute dispatches between two barriers, every clamp batch, copy,
//!   clear and memory fill of a recording gets a timestamp pair (the translator writes them, `lists.rs` `seg_open` / `seg_close`).
//!   Each stamp is preceded by a global barrier, so the segments run one after another and the stamps measure the segment and
//!   not the overlap with its neighbours. The mode therefore changes the frame (it removes the overlap the title's barriers
//!   left, and adds two barriers a segment); its total is not the frame time of an ordinary run. What lies between segments
//!   (the title's own barriers, state changes) is reported as "outside segments".
//! - `TESSERA_SKIP_SUBMISSION=n,m`, `TESSERA_SKIP_COMPUTE=1`, `TESSERA_SKIP_PASS_KIND=kind,...`: leave work out of the GPU
//!   submission. Translation, descriptors, texture uploads and sparse binds still happen, so only the GPU work changes. Later
//!   submissions read what the skipped work would have written as the trace's snapshot (or older) data: their cost changes.
//!   The indirect clamp is never skipped (a draw reading unclamped arguments is the device-loss hazard of research/12).
//! - `TESSERA_REPEAT_FRAME=k`: see `submit.rs` `repeat_submission`. It repeats each submission, not the frame.

use std::sync::OnceLock;

/// Timestamp queries of the pool in breakdown mode (two a segment, three reserved for the whole-submission stamps).
pub const BD_QUERIES: u32 = 1 << 16;

/// True when `TESSERA_GPU_BREAKDOWN` is set to something other than `0`.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("TESSERA_GPU_BREAKDOWN").is_ok_and(|v| v != "0"))
}

/// What a timed segment is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum SegKind {
    /// One dynamic-rendering pass (draws, mesh dispatches, indirect draws).
    Graphics,
    /// A stretch of dispatches with no barrier between them.
    Compute,
    /// The replay's own indirect-argument clamp (a batch or a single command).
    Clamp,
    /// A buffer or image copy.
    Copy,
    /// A colour or depth clear.
    Clear,
    /// A bottom-of-pipe memory value write (a fill of the mirror).
    Write,
}

impl SegKind {
    /// The name in tables.
    pub fn name(self) -> &'static str {
        match self {
            SegKind::Graphics => "graphics",
            SegKind::Compute => "compute",
            SegKind::Clamp => "clamp",
            SegKind::Copy => "copy",
            SegKind::Clear => "clear",
            SegKind::Write => "write",
        }
    }
}

/// An attachment of a pass.
#[derive(Clone, Debug)]
pub struct AttInfo {
    /// Attachment slot (0 to 7; 8 for depth).
    pub slot: u32,
    /// Index of the resource object.
    pub id: u64,
    /// Format label.
    pub format: String,
    /// Width of the rendered mip.
    pub w: u32,
    /// Height of the rendered mip.
    pub h: u32,
}

/// What the translator knows about a segment while it records it.
#[derive(Clone, Debug)]
pub struct SegMeta {
    /// Recording of the submission.
    pub recording: u32,
    /// Index among the graphics passes of the recording (0 for other kinds: use `seq`).
    pub pass: u32,
    /// Index among all segments of the recording.
    pub seq: u32,
    /// Kind.
    pub kind: SegKind,
    /// Start query.
    pub q0: u32,
    /// End query (`u32::MAX` while open).
    pub q1: u32,
    /// Attachments (graphics only).
    pub atts: Vec<AttInfo>,
    /// Direct draws (draw, draw indexed).
    pub draws: u64,
    /// Indirect commands (records the commands run).
    pub indirect: u64,
    /// Mesh dispatches and mesh records.
    pub mesh: u64,
    /// Compute dispatches and dispatch records.
    pub dispatches: u64,
    /// Thread groups of the dispatches whose counts the CPU knows (direct dispatches, CPU-bounded indirect records).
    pub groups: u64,
    /// Pipeline object index to number of draws or dispatches.
    pub pipelines: std::collections::BTreeMap<u64, u64>,
}

/// A timed segment, as the report prints it.
#[derive(Clone, Debug, Default)]
pub struct SegReport {
    /// Recording of the submission.
    pub recording: u32,
    /// Graphics pass index in the recording, or segment index for other kinds.
    pub pass: u32,
    /// The kind's name.
    pub kind: &'static str,
    /// Attachments, as `slot:id:format:WxH` joined by spaces.
    pub targets: String,
    /// Size of the first attachment (colour 0, else the first colour, else depth); (0, 0) when none.
    pub size: (u32, u32),
    /// Direct draws.
    pub draws: u64,
    /// Indirect commands.
    pub indirect: u64,
    /// Mesh dispatches.
    pub mesh: u64,
    /// Compute dispatches.
    pub dispatches: u64,
    /// Thread groups known to the CPU.
    pub groups: u64,
    /// The pipelines used most, `index x count`.
    pub pipelines: String,
    /// GPU nanoseconds between the segment's two stamps; 0 when a stamp was not read.
    pub ns: u64,
    /// Both stamps were read.
    pub valid: bool,
}

impl SegMeta {
    /// The report line of this segment given its two stamps in nanoseconds (None when one was not read).
    pub fn report(&self, ns: Option<u64>) -> SegReport {
        let targets: Vec<String> = self.atts.iter().map(|a| format!("{}:{:x}:{}:{}x{}", a.slot, a.id, a.format, a.w, a.h)).collect();
        let size = self.atts.first().map_or((0, 0), |a| (a.w, a.h));
        let mut p: Vec<(u64, u64)> = self.pipelines.iter().map(|(k, v)| (*k, *v)).collect();
        p.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut pipes: Vec<String> = p.iter().take(3).map(|(k, v)| format!("{k:x}x{v}")).collect();
        if p.len() > 3 {
            pipes.push(format!("+{} more", p.len() - 3));
        }
        SegReport {
            recording: self.recording,
            pass: if self.kind == SegKind::Graphics { self.pass } else { self.seq },
            kind: self.kind.name(),
            targets: targets.join(" "),
            size,
            draws: self.draws,
            indirect: self.indirect,
            mesh: self.mesh,
            dispatches: self.dispatches,
            groups: self.groups,
            pipelines: pipes.join(","),
            ns: ns.unwrap_or(0),
            valid: ns.is_some(),
        }
    }
}

/// What `TESSERA_SKIP_*` ask for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Switches {
    /// Submissions (1-based, in trace order) whose GPU work is left out.
    pub submissions: Vec<u32>,
    /// Compute dispatches (direct and indirect) are not issued.
    pub compute: bool,
    /// Every graphics draw and mesh dispatch is not issued.
    pub graphics: bool,
    /// Draws with a mesh shader pipeline are not issued.
    pub mesh: bool,
    /// Draws with a vertex shader pipeline are not issued.
    pub vertex: bool,
    /// Buffer and image copies are not issued.
    pub copy: bool,
    /// Clears are not issued.
    pub clear: bool,
    /// Memory value writes are not issued.
    pub write: bool,
    /// Graphics draws into a target of this size (width, height of the first bound attachment) are not issued.
    pub sizes: Vec<(u32, u32)>,
}

impl Switches {
    /// Parses the three variables' values. Unknown tokens are returned as errors so a typo does not run the whole frame silently.
    pub fn parse(submissions: Option<&str>, compute: Option<&str>, kinds: Option<&str>) -> Result<Switches, String> {
        let mut s = Switches::default();
        if let Some(v) = submissions {
            for t in v.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                s.submissions.push(t.parse().map_err(|_| format!("TESSERA_SKIP_SUBMISSION: {t:?} is not a number"))?);
            }
        }
        s.compute = compute.is_some_and(|v| v != "0");
        if let Some(v) = kinds {
            for t in v.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                match t {
                    "compute" => s.compute = true,
                    "graphics" => s.graphics = true,
                    "mesh" => s.mesh = true,
                    "vertex" => s.vertex = true,
                    "copy" => s.copy = true,
                    "clear" => s.clear = true,
                    "write" => s.write = true,
                    _ => {
                        let Some(sz) = t.strip_prefix("size:") else { return Err(format!("TESSERA_SKIP_PASS_KIND: unknown kind {t:?} (compute, graphics, mesh, vertex, copy, clear, write, size:WxH)")) };
                        let (w, h) = sz.split_once('x').ok_or_else(|| format!("TESSERA_SKIP_PASS_KIND: {t:?} is not size:WxH"))?;
                        s.sizes.push((w.parse().map_err(|_| format!("bad width in {t:?}"))?, h.parse().map_err(|_| format!("bad height in {t:?}"))?));
                    }
                }
            }
        }
        Ok(s)
    }

    /// True when anything is switched off.
    pub fn any(&self) -> bool {
        *self != Switches::default()
    }
}

/// The switches of this process, read once. A bad value stops the run (exit 2) before any GPU work.
pub fn switches() -> &'static Switches {
    static S: OnceLock<Switches> = OnceLock::new();
    S.get_or_init(|| {
        let var = |n: &str| std::env::var(n).ok();
        match Switches::parse(var("TESSERA_SKIP_SUBMISSION").as_deref(), var("TESSERA_SKIP_COMPUTE").as_deref(), var("TESSERA_SKIP_PASS_KIND").as_deref()) {
            Ok(s) => {
                if s.any() {
                    eprintln!("tessera: SWITCHES ACTIVE, the frame is not the title's: {s:?}");
                }
                s
            }
            Err(e) => {
                eprintln!("tessera-replay: {e}");
                std::process::exit(2);
            }
        }
    })
}

/// `TESSERA_REPEAT_FRAME=k`: how many extra runs of every submission (0 when unset).
pub fn repeat_count() -> u32 {
    static K: OnceLock<u32> = OnceLock::new();
    *K.get_or_init(|| std::env::var("TESSERA_REPEAT_FRAME").ok().and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// True when submission `n` (1-based) is repeated: `TESSERA_REPEAT_FRAME` set, and `TESSERA_REPEAT_ONLY` (a list) absent or naming `n`.
pub fn repeats(n: u32) -> bool {
    static ONLY: OnceLock<Option<Vec<u32>>> = OnceLock::new();
    repeat_count() > 0 && ONLY.get_or_init(|| std::env::var("TESSERA_REPEAT_ONLY").ok().map(|v| v.split(',').filter_map(|t| t.trim().parse().ok()).collect())).as_ref().is_none_or(|l| l.contains(&n))
}

/// Prints the breakdown tables of a run: the slowest segments, totals by class, by target size, and by submission.
/// The full list goes to `$TESSERA_DATA_DIR/breakdown-<value of TESSERA_GPU_BREAKDOWN>.tsv` when that variable is set.
pub fn print(subs: &[crate::replay::SubmissionReport]) {
    use std::collections::BTreeMap;
    let ms = |ns: u64| ns as f64 / 1e6;
    let mut all: Vec<(usize, &SegReport)> = Vec::new();
    for (i, s) in subs.iter().enumerate() {
        for g in &s.segments {
            all.push((i + 1, g));
        }
    }
    if all.is_empty() {
        return;
    }
    let top: usize = std::env::var("TESSERA_GPU_BREAKDOWN_TOP").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    let mut sorted = all.clone();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.1.ns));
    println!("gpu breakdown (TESSERA_GPU_BREAKDOWN: every stamp follows a global barrier; the mode changes the frame, see breakdown.rs):");
    println!("  slowest {} of {} segments: sub rec pass kind  ms  draws indirect mesh dispatches groups  pipelines  targets (slot:object:format:WxH)", top.min(sorted.len()), sorted.len());
    for (sub, g) in sorted.iter().take(top) {
        println!(
            "  {:>3} {:>3} {:>4} {:<8} {:>8.3}  d{:<5} i{:<5} m{:<5} c{:<5} g{:<8} {:<28} {}{}",
            sub,
            g.recording,
            g.pass,
            g.kind,
            ms(g.ns),
            g.draws,
            g.indirect,
            g.mesh,
            g.dispatches,
            g.groups,
            g.pipelines,
            g.targets,
            if g.valid { "" } else { "  (stamp not read)" }
        );
    }
    let mut by_class: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    let mut by_size: BTreeMap<(u32, u32), (u64, u64, u64)> = BTreeMap::new();
    let mut invalid = 0;
    for (_, g) in &all {
        let e = by_class.entry(g.kind).or_default();
        e.0 += 1;
        e.1 += g.ns;
        if !g.valid {
            invalid += 1;
        }
        if g.kind == "graphics" {
            let e = by_size.entry(g.size).or_default();
            e.0 += 1;
            e.1 += g.ns;
            e.2 += g.draws + g.indirect + g.mesh;
        }
    }
    let seg_total: u64 = all.iter().map(|(_, g)| g.ns).sum();
    let sub_total: u64 = subs.iter().filter(|s| s.total_valid).map(|s| s.gpu_total_ns).sum();
    println!("  totals by class (segments, ms):");
    for (k, (n, ns)) in &by_class {
        println!("    {k:<9} {n:>6} {:>9.3} ms", ms(*ns));
    }
    println!("    all segments {:>9.3} ms; submissions' whole-span sum in this run {:>9.3} ms; outside segments (title barriers, state, gaps) {:>9.3} ms; segments with a stamp not read: {invalid}", ms(seg_total), ms(sub_total), ms(sub_total.saturating_sub(seg_total)));
    println!("  graphics passes by target size (first attachment): passes, ms, draws+indirect+mesh commands");
    let mut sizes: Vec<_> = by_size.into_iter().collect();
    sizes.sort_by_key(|a| std::cmp::Reverse(a.1.1));
    for ((w, h), (n, ns, c)) in sizes {
        println!("    {w:>5}x{h:<5} {n:>5} {:>9.3} ms {c:>7}", ms(ns));
    }
    println!("  by submission (ms): graphics compute clamp copy clear write | outside segments | whole span | breakdown barriers added | segments dropped for a full query pool");
    for (i, s) in subs.iter().enumerate() {
        if s.segments.is_empty() {
            continue;
        }
        let mut c: BTreeMap<&str, u64> = BTreeMap::new();
        for g in &s.segments {
            *c.entry(g.kind).or_default() += g.ns;
        }
        let g = |k: &str| ms(c.get(k).copied().unwrap_or(0));
        let sum: u64 = c.values().sum();
        println!(
            "    {:>2}: {:>8.3} {:>8.3} {:>8.3} {:>8.3} {:>8.3} {:>8.3} | {:>8.3} | {:>8.3} | {} | {}",
            i + 1,
            g("graphics"),
            g("compute"),
            g("clamp"),
            g("copy"),
            g("clear"),
            g("write"),
            ms(s.gpu_total_ns.saturating_sub(sum)),
            ms(s.gpu_total_ns),
            s.bd_barriers,
            s.seg_overflow
        );
    }
    if let Some(dir) = std::env::var_os("TESSERA_DATA_DIR") {
        let tag: String = std::env::var("TESSERA_GPU_BREAKDOWN").unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        let path = std::path::Path::new(&dir).join(format!("breakdown-{tag}.tsv"));
        let mut out = String::from("submission\trecording\tpass\tkind\tms\tdraws\tindirect\tmesh\tdispatches\tgroups\tpipelines\ttargets\n");
        for (sub, g) in &all {
            out.push_str(&format!("{sub}\t{}\t{}\t{}\t{:.4}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n", g.recording, g.pass, g.kind, ms(g.ns), g.draws, g.indirect, g.mesh, g.dispatches, g.groups, g.pipelines, g.targets));
        }
        match std::fs::write(&path, out) {
            Ok(()) => println!("  all segments written to {}", path.display()),
            Err(e) => println!("  could not write {}: {e}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pure parsing.
    #[test]
    fn switches_parse() {
        let s = Switches::parse(Some("19, 22"), Some("1"), Some("mesh,size:1920x1080,copy")).unwrap();
        assert_eq!(s.submissions, vec![19, 22]);
        assert!(s.compute && s.mesh && s.copy && !s.graphics);
        assert_eq!(s.sizes, vec![(1920, 1080)]);
        assert!(Switches::parse(None, None, Some("bogus")).is_err());
        assert!(!Switches::parse(None, Some("0"), None).unwrap().any());
    }
}
