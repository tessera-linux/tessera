//! Pipeline pre-warming (`TESSERA_PIPELINE_WARM=1`, default off).
//!
//! Every run used to start with a null `VkPipelineCache` and build about 2,500 pipelines when the world loaded
//! (measured, live29 period 1081: `pipe_n=2475`), while draws whose pipeline was not ready were dropped
//! (`docs/research/40-dropped-draws.md`). With the switch on:
//!
//! 1. One `VkPipelineCache` lives in a file under [`ENV_DIR`] (outside the repository, named by the device's
//!    `pipelineCacheUUID`). It is passed to every pipeline creation and saved every 60 s and at shutdown.
//! 2. Every pipeline variant a draw used is written to a used list in the same directory. The key of a
//!    definition is a hash of its content ([`def_key`] in `pipelines.rs`), because object ids change between runs.
//! 3. When a definition arrives whose key is on the list, its variants are queued at low priority behind the
//!    builds that draws asked for ([`WarmQueue`]).
//!
//! `VkPipelineCache` thread safety: `vk.xml` marks the `pipelineCache` parameter of `vkCreateGraphicsPipelines` and
//! `vkCreateComputePipelines` `externsync="maybe"`, and `vkGetPipelineCacheData` carries no `externsync`; the core
//! flag `VK_PIPELINE_CACHE_CREATE_EXTERNALLY_SYNCHRONIZED_BIT` exists to opt in to external synchronisation. So a
//! cache created without the flag (as here) may be used from several threads (sourced:
//! `/usr/share/vulkan/registry/vk.xml`). The spec prose itself is not installed on this machine: unverified in text.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The environment switch.
pub const ENV_ON: &str = "TESSERA_PIPELINE_WARM";
/// The directory of the cache and the used list. Defaults to `$XDG_CACHE_HOME/tessera`
/// or `$HOME/.cache/tessera` when the cache home is unset or empty.
pub const ENV_DIR: &str = "TESSERA_PIPELINE_CACHE_DIR";
/// The slow-build tier switch (needs `TESSERA_PIPELINE_WARM=1`; default off).
pub const ENV_SLOW: &str = "TESSERA_PIPELINE_SLOW";
/// Seconds between saves.
pub const SAVE_EVERY_SECS: u64 = 60;
/// The first word of the counter line.
pub const PREFIX: &str = "tessera-pipe:";

/// The settings of a run with pre-warming on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Where the cache file and the used list live.
    pub dir: PathBuf,
    /// `TESSERA_PIPELINE_SLOW=1`: remember slow builds and cap their pre-warm.
    pub slow: bool,
}

impl Config {
    /// Reads the settings through `get` (the environment in production). `None` when the switch is off, `Some(Err)`
    /// when it is on and the directory is refused.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Option<Result<Config, String>> {
        if !get(ENV_ON).is_some_and(|v| !v.is_empty() && v != "0") {
            return None;
        }
        let path = |key| get(key).filter(|v| !v.is_empty()).map(PathBuf::from);
        let Some(dir) = path(ENV_DIR).or_else(|| {
            path("XDG_CACHE_HOME")
                .or_else(|| path("HOME").map(|home| home.join(".cache")))
                .map(|cache| cache.join("tessera"))
        }) else {
            return Some(Err(format!("set {ENV_DIR}, XDG_CACHE_HOME or HOME to locate the pipeline cache")));
        };
        let slow = get(ENV_SLOW).is_some_and(|v| !v.is_empty() && v != "0");
        Some(refuse_in_repo(&dir, &repo_roots()).map(|()| Config { dir, slow }))
    }
}

/// Directories that hold a repository this binary was built from or runs in: every ancestor of the crate's source
/// directory and of the current directory that holds a `.git` entry, and the workspace root of this crate.
pub fn repo_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(ws) = manifest.ancestors().nth(2) {
        roots.push(ws.to_path_buf());
    }
    let cwd = std::env::current_dir().ok();
    for start in std::iter::once(manifest).chain(cwd.as_deref()) {
        for a in start.ancestors() {
            if a.join(".git").exists() && !roots.iter().any(|r| r == a) {
                roots.push(a.to_path_buf());
            }
        }
    }
    roots
}

/// An absolute path with `.` and `..` folded and symlinks resolved as far as the path exists.
fn resolve(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    let mut norm = PathBuf::new();
    for c in abs.components() {
        match c {
            std::path::Component::ParentDir => {
                norm.pop();
            }
            std::path::Component::CurDir => {}
            other => norm.push(other),
        }
    }
    // Resolve the longest existing prefix, keep the rest as written.
    let mut tail = Vec::new();
    let mut head = norm.clone();
    loop {
        if let Ok(real) = head.canonicalize() {
            let mut out = real;
            out.extend(tail.iter().rev());
            return out;
        }
        match head.file_name().map(|n| n.to_owned()) {
            Some(n) => {
                tail.push(n);
                if !head.pop() {
                    return norm;
                }
            }
            None => return norm,
        }
    }
}

/// Refuses a directory inside any of `roots` (the repository). Nothing from a run may be written into the tree.
pub fn refuse_in_repo(dir: &Path, roots: &[PathBuf]) -> Result<(), String> {
    let d = resolve(dir);
    for r in roots {
        if d.starts_with(resolve(r)) {
            return Err(format!("{ENV_DIR} {} is inside the repository {}; pick a directory outside it", dir.display(), r.display()));
        }
    }
    Ok(())
}

/// The cache file name for a device: `pipelineCacheUUID` in hex.
pub fn cache_file_name(uuid: &[u8; 16]) -> String {
    let mut s = String::from("pipeline-cache-");
    for b in uuid {
        s.push_str(&format!("{b:02x}"));
    }
    s.push_str(".bin");
    s
}

/// The used list file in `dir`.
pub fn used_file(dir: &Path) -> PathBuf {
    dir.join("used-pipelines.bin")
}

/// An attachment variant of a graphics pipeline, with plain numbers so that it can be written to a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VarKey {
    /// Raw `VkFormat` per colour slot.
    pub colors: [i32; 8],
    /// Raw depth `VkFormat`.
    pub depth: i32,
    /// The rectangle geometry stage variant.
    pub rect_gs: bool,
}

/// One used pipeline: the definition's content key and the variant (`None` for a compute pipeline).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UsedRec {
    /// The content key of the definition.
    pub def: [u8; 32],
    /// The variant.
    pub var: Option<VarKey>,
}

const MAGIC: &[u8; 8] = b"TSPWL1\n\0";
const REC_LEN: usize = 32 + 1 + 32 + 4 + 1;

impl UsedRec {
    fn encode(&self) -> [u8; REC_LEN] {
        let mut b = [0u8; REC_LEN];
        b[..32].copy_from_slice(&self.def);
        if let Some(v) = &self.var {
            b[32] = 1;
            for (i, c) in v.colors.iter().enumerate() {
                b[33 + 4 * i..37 + 4 * i].copy_from_slice(&c.to_le_bytes());
            }
            b[65..69].copy_from_slice(&v.depth.to_le_bytes());
            b[69] = u8::from(v.rect_gs);
        }
        b
    }

    fn decode(b: &[u8]) -> Option<UsedRec> {
        if b.len() < REC_LEN {
            return None;
        }
        let def: [u8; 32] = b[..32].try_into().ok()?;
        let i32_at = |at: usize| i32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let var = match b[32] {
            0 => None,
            1 => {
                let mut colors = [0i32; 8];
                for (i, c) in colors.iter_mut().enumerate() {
                    *c = i32_at(33 + 4 * i);
                }
                Some(VarKey { colors, depth: i32_at(65), rect_gs: b[69] != 0 })
            }
            _ => return None,
        };
        Some(UsedRec { def, var })
    }
}

/// The pipelines earlier runs used, and the ones this run added.
#[derive(Default)]
pub struct UsedList {
    all: HashSet<UsedRec>,
    by_def: HashMap<[u8; 32], Vec<Option<VarKey>>>,
    unflushed: Vec<UsedRec>,
    /// Records read from the file.
    pub loaded: u64,
}

impl UsedList {
    /// Reads a file. A missing or foreign file gives an empty list; a partial last record is ignored.
    pub fn load(path: &Path) -> UsedList {
        let mut l = UsedList::default();
        let Ok(bytes) = std::fs::read(path) else { return l };
        if bytes.len() < MAGIC.len() || &bytes[..MAGIC.len()] != MAGIC {
            return l;
        }
        for chunk in bytes[MAGIC.len()..].as_chunks::<REC_LEN>().0 {
            if let Some(r) = UsedRec::decode(&chunk[..]) {
                l.insert(r);
                l.loaded += 1;
            }
        }
        l.unflushed.clear();
        l
    }

    fn insert(&mut self, r: UsedRec) -> bool {
        if !self.all.insert(r) {
            return false;
        }
        self.by_def.entry(r.def).or_default().push(r.var);
        self.unflushed.push(r);
        true
    }

    /// Notes a used pipeline. True when it was not on the list.
    pub fn record(&mut self, r: UsedRec) -> bool {
        self.insert(r)
    }

    /// The variants earlier runs used for a definition key.
    pub fn variants(&self, def: &[u8; 32]) -> &[Option<VarKey>] {
        self.by_def.get(def).map_or(&[], |v| v.as_slice())
    }

    /// Entries on the list.
    pub fn len(&self) -> usize {
        self.all.len()
    }

    /// True when the list is empty.
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// Appends the records added since the last flush.
    pub fn flush(&mut self, path: &Path) -> std::io::Result<usize> {
        if self.unflushed.is_empty() {
            return Ok(0);
        }
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let fresh = std::fs::metadata(path).map(|m| m.len() < MAGIC.len() as u64).unwrap_or(true);
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        let mut buf = Vec::with_capacity(self.unflushed.len() * REC_LEN + MAGIC.len());
        if fresh {
            f.set_len(0)?;
            buf.extend_from_slice(MAGIC);
        }
        for r in &self.unflushed {
            buf.extend_from_slice(&r.encode());
        }
        f.write_all(&buf)?;
        let n = self.unflushed.len();
        self.unflushed.clear();
        Ok(n)
    }
}

/// A build whose Vulkan creation call took at least this long is a slow build (upstream VIctory uses the same bound).
pub const SLOW_NS: u64 = 1_000_000_000;

/// The slow-pipelines file in `dir`.
pub fn slow_file(dir: &Path) -> PathBuf {
    dir.join("slow-pipelines.bin")
}

/// At most this many workers run pre-warm builds of remembered-slow keys at once.
pub fn slow_cap(workers: usize) -> usize {
    (workers / 4).max(1)
}

const SLOW_MAGIC: &[u8; 8] = b"TSPSL1\n\0";

/// Pipelines (definition key and variant) whose build took [`SLOW_NS`] or more in this or an earlier run.
#[derive(Default)]
pub struct SlowList {
    all: HashSet<UsedRec>,
    dirty: bool,
    /// Records read from the file.
    pub loaded: u64,
}

impl SlowList {
    /// Reads a file. A missing or foreign file gives an empty list; a partial last record is ignored.
    pub fn load(path: &Path) -> SlowList {
        let mut l = SlowList::default();
        let Ok(bytes) = std::fs::read(path) else { return l };
        if bytes.len() < SLOW_MAGIC.len() || &bytes[..SLOW_MAGIC.len()] != SLOW_MAGIC {
            return l;
        }
        for chunk in bytes[SLOW_MAGIC.len()..].as_chunks::<REC_LEN>().0 {
            if let Some(r) = UsedRec::decode(&chunk[..]) {
                l.all.insert(r);
                l.loaded += 1;
            }
        }
        l
    }

    /// True when an earlier build of `r` was slow.
    pub fn contains(&self, r: &UsedRec) -> bool {
        self.all.contains(r)
    }

    /// Notes a finished build. True when it was slow (`create_ns >= SLOW_NS`) and not yet on the list.
    pub fn note(&mut self, r: UsedRec, create_ns: u64) -> bool {
        if create_ns < SLOW_NS || !self.all.insert(r) {
            return false;
        }
        self.dirty = true;
        true
    }

    /// Entries on the list.
    pub fn len(&self) -> usize {
        self.all.len()
    }

    /// True when the list is empty.
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// Rewrites the file atomically when entries were added since the last save. Returns whether it wrote.
    pub fn save(&mut self, path: &Path) -> std::io::Result<bool> {
        if !self.dirty {
            return Ok(false);
        }
        let mut buf = Vec::with_capacity(SLOW_MAGIC.len() + self.all.len() * REC_LEN);
        buf.extend_from_slice(SLOW_MAGIC);
        for r in &self.all {
            buf.extend_from_slice(&r.encode());
        }
        write_atomic(path, &buf)?;
        self.dirty = false;
        Ok(true)
    }
}

/// Jobs in two priorities: builds that draws asked for come out before pre-warm builds. Pre-warm jobs may be marked
/// slow; `slow_cap` bounds how many of those run at once (`usize::MAX`: no bound, today's behaviour).
pub struct WarmQueue<T> {
    hi: VecDeque<T>,
    lo: VecDeque<LoJob<T>>,
    /// Set at shutdown: workers leave when both queues are empty.
    pub closed: bool,
    /// Most slow pre-warm jobs running at once.
    pub slow_cap: usize,
    slow_running: usize,
    held: u64,
}

struct LoJob<T> {
    job: T,
    slow: bool,
    /// Counted in `held` already.
    skipped: bool,
}

impl<T> Default for WarmQueue<T> {
    fn default() -> Self {
        WarmQueue { hi: VecDeque::new(), lo: VecDeque::new(), closed: false, slow_cap: usize::MAX, slow_running: 0, held: 0 }
    }
}

impl<T> WarmQueue<T> {
    /// A build a draw (or the old eager path) asked for.
    pub fn push_hi(&mut self, t: T) {
        self.hi.push_back(t);
    }

    /// A pre-warm build.
    pub fn push_lo(&mut self, t: T) {
        self.push_lo_slow(t, false);
    }

    /// A pre-warm build, marked slow when an earlier run found its key slow.
    pub fn push_lo_slow(&mut self, t: T, slow: bool) {
        self.lo.push_back(LoJob { job: t, slow, skipped: false });
    }

    /// The next job: draw-requested first, in order, then pre-warm.
    pub fn pop(&mut self) -> Option<T> {
        self.pop_capped().map(|(t, _)| t)
    }

    /// Like [`WarmQueue::pop`], but a slow pre-warm job is passed over while `slow_cap` of them run. The flag is true
    /// for a slow pre-warm job: the caller must call [`WarmQueue::slow_done`] when that build ends.
    pub fn pop_capped(&mut self) -> Option<(T, bool)> {
        if let Some(t) = self.hi.pop_front() {
            return Some((t, false));
        }
        let at_cap = self.slow_running >= self.slow_cap;
        let mut i = 0;
        while i < self.lo.len() {
            let j = &mut self.lo[i];
            if j.slow && at_cap {
                if !j.skipped {
                    j.skipped = true;
                    self.held += 1;
                }
                i += 1;
                continue;
            }
            let j = self.lo.remove(i).expect("index is in range");
            if j.slow {
                self.slow_running += 1;
            }
            return Some((j.job, j.slow));
        }
        None
    }

    /// A slow pre-warm build ended.
    pub fn slow_done(&mut self) {
        self.slow_running = self.slow_running.saturating_sub(1);
    }

    /// Slow pre-warm jobs that were passed over at least once because of the cap.
    pub fn held_back(&self) -> u64 {
        self.held
    }

    /// Moves the first pre-warm job that `pred` accepts to the draw-requested queue. True when one moved. A slow job
    /// moved this way is a draw's build: the cap does not apply to it.
    pub fn promote(&mut self, pred: impl Fn(&T) -> bool) -> bool {
        match self.lo.iter().position(|j| pred(&j.job)) {
            Some(i) => {
                let j = self.lo.remove(i).expect("position is in range");
                self.hi.push_back(j.job);
                true
            }
            None => false,
        }
    }

    /// Jobs waiting at low priority.
    pub fn low_len(&self) -> usize {
        self.lo.len()
    }
}

/// Counters of the pre-warm path.
#[derive(Default)]
pub struct WarmStats {
    /// Bytes of the cache file given to the driver.
    pub cache_loaded_bytes: AtomicU64,
    /// Bytes of the cache written last.
    pub cache_saved_bytes: AtomicU64,
    /// Records read from the used list.
    pub list_loaded: AtomicU64,
    /// Pre-warm builds queued.
    pub queued: AtomicU64,
    /// First uses of a pipeline that was already built (or being built) thanks to pre-warm.
    pub hits: AtomicU64,
    /// Builds a draw asked for that pre-warm had not queued.
    pub missed: AtomicU64,
    /// Used list entries written.
    pub list_saved: AtomicU64,
}

impl WarmStats {
    /// The counter line.
    pub fn line(&self) -> String {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        format!(
            "{PREFIX} warm cache_loaded_bytes={} cache_saved_bytes={} list_loaded={} list_saved={} prewarm_queued={} prewarm_hits={} builds_missed={}",
            g(&self.cache_loaded_bytes),
            g(&self.cache_saved_bytes),
            g(&self.list_loaded),
            g(&self.list_saved),
            g(&self.queued),
            g(&self.hits),
            g(&self.missed)
        )
    }
}

/// Writes `bytes` to `path` through a temporary file in the same directory.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tessera-warm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn rec(n: u8, var: Option<VarKey>) -> UsedRec {
        UsedRec { def: [n; 32], var }
    }

    #[test]
    fn path_inside_the_repo_is_refused() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf();
        assert!(refuse_in_repo(&root.join("cache"), std::slice::from_ref(&root)).is_err());
        assert!(refuse_in_repo(&root.join("a/../b/c"), std::slice::from_ref(&root)).is_err());
        assert!(refuse_in_repo(&root, std::slice::from_ref(&root)).is_err());
        let outside = scratch("outside");
        assert!(refuse_in_repo(&outside, std::slice::from_ref(&root)).is_ok());
        // A `..` that leads back into the tree is caught.
        assert!(refuse_in_repo(&outside.join("../..").join(root.strip_prefix("/").unwrap()), &[root]).is_err());
    }

    #[test]
    fn the_real_roots_refuse_the_crate_directory() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        assert!(refuse_in_repo(&manifest.join("cache"), &repo_roots()).is_err());
    }

    #[test]
    fn switch_off_gives_no_config_and_writes_nothing() {
        let dir = scratch("off");
        let env = |k: &str| (k == ENV_DIR).then(|| dir.to_string_lossy().into_owned());
        assert!(Config::from_env(env).is_none());
        let zero = |k: &str| match k {
            ENV_ON => Some("0".to_string()),
            ENV_DIR => Some(dir.to_string_lossy().into_owned()),
            _ => None,
        };
        assert!(Config::from_env(zero).is_none());
        assert!(!dir.exists());
    }

    #[test]
    fn switch_on_uses_the_default_dir_and_refuses_a_repo_dir() {
        for (xdg, expected) in [("/tmp/cache", "/tmp/cache/tessera"), ("", "/tmp/home/.cache/tessera")] {
            let on = |k: &str| match k {
                ENV_ON => Some("1".to_string()),
                "XDG_CACHE_HOME" => Some(xdg.to_string()),
                "HOME" => Some("/tmp/home".to_string()),
                _ => None,
            };
            assert_eq!(Config::from_env(on).unwrap().unwrap().dir, PathBuf::from(expected));
        }
        let no_dir = |k: &str| (k == ENV_ON).then(|| "1".to_string());
        assert!(Config::from_env(no_dir).unwrap().is_err());
        let manifest = env!("CARGO_MANIFEST_DIR").to_string();
        let bad = move |k: &str| match k {
            ENV_ON => Some("1".to_string()),
            ENV_DIR => Some(manifest.clone()),
            _ => None,
        };
        assert!(Config::from_env(bad).unwrap().is_err());
    }

    #[test]
    fn used_list_round_trip() {
        let dir = scratch("list");
        let path = used_file(&dir);
        let v = VarKey { colors: [37, 0, 0, 0, 0, 0, 0, 91], depth: 126, rect_gs: true };
        let mut l = UsedList::default();
        assert!(l.record(rec(1, Some(v))));
        assert!(l.record(rec(1, None)));
        assert!(l.record(rec(2, Some(VarKey { rect_gs: false, ..v }))));
        assert!(!l.record(rec(1, None)), "a duplicate is not new");
        assert_eq!(l.flush(&path).unwrap(), 3);
        assert_eq!(l.flush(&path).unwrap(), 0);
        assert!(l.record(rec(3, None)));
        assert_eq!(l.flush(&path).unwrap(), 1);
        let back = UsedList::load(&path);
        assert_eq!(back.len(), 4);
        assert_eq!(back.loaded, 4);
        assert_eq!(back.variants(&[1; 32]), &[Some(v), None]);
        assert_eq!(back.variants(&[3; 32]), &[None]);
        assert!(back.variants(&[9; 32]).is_empty());
        // Loading leaves nothing to flush; a torn last record is ignored.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[7u8; 20]).unwrap();
        let mut torn = UsedList::load(&path);
        assert_eq!(torn.len(), 4);
        assert_eq!(torn.flush(&path).unwrap(), 0);
        // A file that is not ours reads as empty.
        std::fs::write(&path, b"not a list at all, just bytes").unwrap();
        assert!(UsedList::load(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prewarm_comes_out_behind_draw_requested_builds() {
        let mut q: WarmQueue<&str> = WarmQueue::default();
        q.push_lo("warm1");
        q.push_lo("warm2");
        q.push_hi("draw1");
        q.push_lo("warm3");
        q.push_hi("draw2");
        assert_eq!(q.low_len(), 3);
        assert_eq!(q.pop(), Some("draw1"));
        assert_eq!(q.pop(), Some("draw2"));
        // A draw now asks for warm3: it jumps ahead of warm1 and warm2.
        assert!(q.promote(|t| *t == "warm3"));
        assert!(!q.promote(|t| *t == "warm3"));
        assert_eq!(q.pop(), Some("warm3"));
        assert_eq!(q.pop(), Some("warm1"));
        q.push_hi("draw3");
        assert_eq!(q.pop(), Some("draw3"));
        assert_eq!(q.pop(), Some("warm2"));
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn cache_file_is_named_by_uuid() {
        let mut u = [0u8; 16];
        u[0] = 0xab;
        u[15] = 0x01;
        assert_eq!(cache_file_name(&u), "pipeline-cache-ab000000000000000000000000000001.bin");
    }

    #[test]
    fn atomic_write_replaces_the_file() {
        let dir = scratch("atomic");
        let p = dir.join("x.bin");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"three").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"three");
        assert!(!p.with_extension("tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stats_line_names_every_counter() {
        let s = WarmStats::default();
        s.hits.fetch_add(2, Ordering::Relaxed);
        let l = s.line();
        for k in ["cache_loaded_bytes=0", "cache_saved_bytes=0", "list_loaded=0", "prewarm_queued=0", "prewarm_hits=2", "builds_missed=0"] {
            assert!(l.contains(k), "{l}");
        }
    }

    fn slow_rec(n: u8) -> UsedRec {
        rec(n, None)
    }

    #[test]
    fn slow_list_round_trip_and_threshold() {
        let dir = scratch("slow");
        let path = slow_file(&dir);
        let mut l = SlowList::default();
        assert!(!l.note(slow_rec(1), SLOW_NS - 1), "just under the bound is not slow");
        assert!(l.note(slow_rec(2), SLOW_NS), "the bound itself is slow");
        assert!(l.note(slow_rec(3), SLOW_NS * 30));
        assert!(!l.note(slow_rec(3), SLOW_NS * 30), "a duplicate is not new");
        assert_eq!(l.len(), 2);
        assert!(l.save(&path).unwrap());
        assert!(!l.save(&path).unwrap(), "nothing new, nothing written");
        let v = VarKey { colors: [37, 0, 0, 0, 0, 0, 0, 91], depth: 126, rect_gs: true };
        assert!(l.note(rec(4, Some(v)), SLOW_NS));
        assert!(l.save(&path).unwrap());
        let back = SlowList::load(&path);
        assert_eq!(back.loaded, 3);
        assert!(back.contains(&slow_rec(2)) && back.contains(&slow_rec(3)) && back.contains(&rec(4, Some(v))));
        assert!(!back.contains(&slow_rec(1)));
        assert!(!back.contains(&rec(4, None)), "the variant is part of the key");
        std::fs::write(&path, b"not a list at all, just bytes").unwrap();
        assert!(SlowList::load(&path).is_empty());
        assert!(SlowList::load(&dir.join("missing")).is_empty());
        assert_eq!(slow_cap(16), 4);
        assert_eq!(slow_cap(3), 1);
        assert_eq!(slow_cap(1), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slow_warm_builds_are_capped_and_others_pass() {
        let mut q: WarmQueue<&str> = WarmQueue { slow_cap: 2, ..Default::default() };
        q.push_lo_slow("s1", true);
        q.push_lo_slow("s2", true);
        q.push_lo_slow("s3", true);
        q.push_lo("f1");
        q.push_lo_slow("s4", true);
        q.push_lo("f2");
        assert_eq!(q.pop_capped(), Some(("s1", true)));
        assert_eq!(q.pop_capped(), Some(("s2", true)));
        // The cap holds: s3 and s4 are passed over, the ordinary jobs go ahead in order.
        assert_eq!(q.pop_capped(), Some(("f1", false)));
        assert_eq!(q.pop_capped(), Some(("f2", false)));
        assert_eq!(q.pop_capped(), None);
        assert_eq!(q.held_back(), 2);
        assert_eq!(q.low_len(), 2);
        // Asking again does not count the same jobs twice.
        assert_eq!(q.pop_capped(), None);
        assert_eq!(q.held_back(), 2);
        q.slow_done();
        assert_eq!(q.pop_capped(), Some(("s3", true)));
        assert_eq!(q.pop_capped(), None);
        q.slow_done();
        q.slow_done();
        assert_eq!(q.pop_capped(), Some(("s4", true)));
    }

    #[test]
    fn draw_requested_builds_are_never_capped() {
        let mut q: WarmQueue<&str> = WarmQueue { slow_cap: 1, ..Default::default() };
        q.push_lo_slow("s1", true);
        q.push_lo_slow("s2", true);
        assert_eq!(q.pop_capped(), Some(("s1", true)));
        // A draw asks for the held slow key: it is built at once, ahead of all warm jobs, and does not take a cap slot.
        assert!(q.promote(|t| *t == "s2"));
        q.push_hi("draw");
        assert_eq!(q.pop_capped(), Some(("s2", false)));
        assert_eq!(q.pop_capped(), Some(("draw", false)));
        assert_eq!(q.pop_capped(), None);
        assert_eq!(q.held_back(), 0);
        // A slow key requested by a draw from the start goes straight to the draw queue.
        q.push_hi("slow-key-draw");
        assert_eq!(q.pop_capped(), Some(("slow-key-draw", false)));
    }

    #[test]
    fn switch_off_changes_nothing() {
        // Config: the slow switch is off unless set, and `0` is off.
        let dir = scratch("slow-switch");
        for (value, expected) in [(None, false), (Some("0"), false), (Some("1"), true)] {
            let get = |key: &str| match key {
                ENV_ON => Some("1".to_string()),
                ENV_DIR => Some(dir.to_string_lossy().into_owned()),
                ENV_SLOW => value.map(str::to_string),
                _ => None,
            };
            assert_eq!(Config::from_env(get).unwrap().unwrap().slow, expected);
        }
        // Queue: with no cap and no slow marks, the order is the old one, and nothing is held.
        let mut q: WarmQueue<u32> = WarmQueue::default();
        assert_eq!(q.slow_cap, usize::MAX);
        for i in 0..10 {
            q.push_lo(i);
        }
        q.push_hi(100);
        assert_eq!(q.pop(), Some(100));
        for i in 0..10 {
            assert_eq!(q.pop_capped(), Some((i, false)));
        }
        assert_eq!(q.held_back(), 0);
        // Even marked slow, no cap means no hold.
        q.push_lo_slow(1, true);
        q.push_lo_slow(2, true);
        assert_eq!(q.pop_capped(), Some((1, true)));
        assert_eq!(q.pop_capped(), Some((2, true)));
        assert_eq!(q.held_back(), 0);
    }
}
