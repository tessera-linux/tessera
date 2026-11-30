//! Live HUD timing and premultiplied software rasterisation. Layout and colours follow
//! VIctory-xmem's `crates/victory-gpu/src/host/panel.rs`.
//!
//! The panel is drawn at its own pixel size and shown 1:1. Its size follows the window: the 8x8 font is drawn at a
//! scale in steps of one half (1, 1.5, 2, ...), chosen so the panel is about [`TARGET_SHARE`] of the window width times
//! `TESSERA_HUD_SCALE`. Half steps make glyph pixels 1 or 2 pixels wide in turn (nothing is blended), so text stays sharp.

use crate::drops;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_millis(250);
const WINDOW: usize = 240;
const GRAPH_BARS: usize = 110;
const HITCH_MS: f64 = 80.0;
/// Character cells in a row, in both modes.
const CELLS: usize = 62;
/// Rows of the full panel that the scale choice reserves height for.
const MAX_ROWS: usize = 24;
/// The share of the window width the panel should take at `TESSERA_HUD_SCALE=1`.
const TARGET_SHARE: f64 = 0.40;
const DROP_KEYS: usize = drops::KEYS;
const SETTLE_SITES: usize = 12;
const RUN_CHARS: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Full,
    Compact,
}

/// A fixed array of counters that has `Default` for any length.
#[derive(Clone, Copy)]
pub(super) struct Cells<const N: usize>(pub(super) [u64; N]);

impl<const N: usize> Default for Cells<N> {
    fn default() -> Self {
        Self([0; N])
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Counters {
    pub(super) busy_ns: u64,
    pub(super) stage_ns: [u64; 5],
    pub(super) fence_in_copy_ns: u64,
    pub(super) gpu_ns: u64,
    pub(super) draws: u64,
    pub(super) dispatches: u64,
    pub(super) dropped_draws: u64,
    pub(super) unready: u64,
    pub(super) slots_read: u64,
    pub(super) slots_changed: u64,
    /// Per drop key: the period count `drops::peek` shows (it restarts when the period line drains it).
    pub(super) drops: Cells<DROP_KEYS>,
    pub(super) settle_n: u64,
    pub(super) settle_ns: u64,
    /// Per settle site: where a submission was first observed to need finishing, since the start.
    pub(super) sites: Cells<SETTLE_SITES>,
    pub(super) twins_made: u64,
    pub(super) twin_passes: u64,
}

struct Point {
    time: Instant,
    counters: Counters,
}

#[derive(Default)]
struct Settle {
    per_present: f64,
    ms_per_present: f64,
    top: Option<(&'static str, f64)>,
}

#[derive(Default)]
struct Window {
    presents: u64,
    run: String,
    switches: Vec<String>,
    ms: f64,
    fps: f64,
    worst: f64,
    low: f64,
    hitches: usize,
    bars: Vec<f64>,
    busy: f64,
    idle: f64,
    stages: [f64; 5],
    gpu: f64,
    draws: f64,
    dispatches: f64,
    dropped: f64,
    unready: f64,
    read: f64,
    changed: f64,
    /// Per present, by key name, only the keys that dropped something.
    drop_rates: Vec<(&'static str, f64)>,
    settle: Option<Settle>,
    /// Twins made since the start, conversion passes per present.
    twin: Option<(u64, f64)>,
    /// Skip cadence, presents rendered and skipped since the start.
    skip: Option<(u64, u64, u64)>,
}

pub(super) struct HudStats {
    mode: Mode,
    last_paint: Option<Instant>,
    points: VecDeque<Point>,
    calls: u64,
    every: u64,
    run: String,
    switches: Vec<String>,
    twin_on: bool,
    ring: usize,
    user_scale: Option<f64>,
    drop_names: [&'static str; DROP_KEYS],
    site_names: [&'static str; SETTLE_SITES],
    drop_prev: [u64; DROP_KEYS],
    drop_cum: [u64; DROP_KEYS],
    #[cfg(feature = "window")]
    proc: ProcCpu,
    #[cfg(feature = "window")]
    memory_budget: bool,
}

impl HudStats {
    pub(super) fn new(value: Option<&str>) -> Option<Self> {
        let mode = match value.map(str::trim) {
            Some("full") => Mode::Full,
            Some("compact") => Mode::Compact,
            _ => return None,
        };
        Some(Self {
            mode,
            last_paint: None,
            points: VecDeque::with_capacity(WINDOW + 1),
            calls: 0,
            every: 1,
            run: String::new(),
            switches: Vec::new(),
            twin_on: false,
            ring: 1,
            user_scale: None,
            drop_names: ["other"; DROP_KEYS],
            site_names: ["site"; SETTLE_SITES],
            drop_prev: [0; DROP_KEYS],
            drop_cum: [0; DROP_KEYS],
            #[cfg(feature = "window")]
            proc: ProcCpu::default(),
            #[cfg(feature = "window")]
            memory_budget: false,
        })
    }

    /// Reads the environment once: the run name, the switches that change behaviour, the skip cadence and the scale.
    pub(super) fn configure(&mut self, get: &dyn Fn(&str) -> Option<String>) {
        self.run = run_name(get("RUN").as_deref());
        self.switches = switch_tags(get);
        let var = |name: &str| get(&format!("TESSERA_{name}"));
        self.every = skip_every(var("LIVE_SKIP").as_deref());
        self.twin_on = var("DEPTH_TWIN").is_some_and(|v| v.trim() == "1");
        self.ring = ring_depth(var("FENCE_RING").as_deref());
        self.user_scale = parse_scale(var("HUD_SCALE").as_deref());
    }

    /// The key and settle-site names, in the order of the counters.
    pub(super) fn set_names(&mut self, drop_names: [&'static str; DROP_KEYS], site_names: [&'static str; SETTLE_SITES]) {
        self.drop_names = drop_names;
        self.site_names = site_names;
    }

    pub(super) fn full(&self) -> bool {
        self.mode == Mode::Full
    }

    #[cfg(feature = "window")]
    pub(super) fn enable_memory_budget(&mut self, gpu: &tessera_pool::Gpu) {
        // VK_EXT_memory_budget is a physical-device query. Vulkan's extension rules require
        // advertisement by the physical device, with no logical-device enablement for this query.
        // SAFETY: the instance and physical device are live.
        self.memory_budget = unsafe {
            gpu.instance
                .enumerate_device_extension_properties(gpu.physical)
                .is_ok_and(|extensions| {
                    extensions.iter().any(|extension| {
                        extension.extension_name_as_c_str().ok() == Some(ash::ext::memory_budget::NAME)
                    })
                })
        };
    }

    /// Presents so far: only rendered presents call `record`, and with `TESSERA_LIVE_SKIP=n` they are presents 1, n+1, ...
    fn presents(&self) -> u64 {
        if self.calls == 0 { 0 } else { (self.calls - 1) * self.every + 1 }
    }

    pub(super) fn record(&mut self, time: Instant, mut counters: Counters) -> bool {
        self.calls += 1;
        // shortcut: the live thread drains the drop counters when it writes the period line, so a read can be lower than
        // the one before. The count between the last read and the drain is lost then (at most one HUD interval's worth).
        for ((cum, prev), raw) in self.drop_cum.iter_mut().zip(self.drop_prev.iter_mut()).zip(counters.drops.0) {
            *cum += if raw >= *prev { raw - *prev } else { raw };
            *prev = raw;
        }
        counters.drops = Cells(self.drop_cum);
        if self.points.len() == WINDOW + 1 {
            self.points.pop_front();
        }
        self.points.push_back(Point { time, counters });
        self.last_paint.is_none_or(|last| time.duration_since(last) >= EVERY)
    }

    #[cfg(feature = "window")]
    pub(super) fn paint(&mut self, info: LiveInfo<'_>, gpu: &tessera_pool::Gpu) -> Bitmap {
        let now = self.points.back().expect("record before painting").time;
        self.last_paint = Some(now);
        let window = self.window();
        let system = if self.full() {
            let mut system = self.proc.sample(now);
            system.vram = self.memory_budget.then(|| device_memory(gpu));
            system
        } else {
            System::default()
        };
        let halves = half_steps(info.window, self.user_scale, CELLS, MAX_ROWS);
        rasterise(self.mode, &window, &info, &system, halves)
    }

    fn window(&self) -> Window {
        let mut w = self.interval();
        w.presents = self.presents();
        w.run = self.run.clone();
        w.switches = self.switches.clone();
        if self.every > 1 {
            let total = self.presents();
            w.skip = Some((self.every, self.calls, total.saturating_sub(self.calls)));
        }
        w
    }

    fn interval(&self) -> Window {
        if self.points.len() < 2 {
            return Window::default();
        }
        let first = &self.points[0];
        let last = &self.points[self.points.len() - 1];
        let mut times: Vec<_> = self
            .points
            .iter()
            .zip(self.points.iter().skip(1))
            .map(|(a, b)| b.time.duration_since(a.time).as_secs_f64() * 1e3)
            .collect();
        let frames = times.len() as f64;
        let ms = last.time.duration_since(first.time).as_secs_f64() * 1e3 / frames;
        let fps = |ms: f64| 1e3 / ms.max(0.001);
        let bars = times[times.len().saturating_sub(GRAPH_BARS)..].to_vec();
        let hitches = times.iter().filter(|&&time| time > HITCH_MS).count();
        times.sort_unstable_by(f64::total_cmp);
        let low = times[(frames * 0.99) as usize];
        let a = &first.counters;
        let b = &last.counters;
        let per_frame = |before, after: u64| after.saturating_sub(before) as f64 / frames;
        let per_ms = |before, after| per_frame(before, after) / 1e6;
        let busy = per_ms(a.busy_ns, b.busy_ns);
        let mut stages = std::array::from_fn(|i| per_ms(a.stage_ns[i], b.stage_ns[i]));
        stages[0] = (stages[0] - per_ms(a.fence_in_copy_ns, b.fence_in_copy_ns)).max(0.0);
        let drop_rates = (0..DROP_KEYS)
            .map(|i| (self.drop_names[i], per_frame(a.drops.0[i], b.drops.0[i])))
            .filter(|&(_, rate)| rate >= 0.05)
            .collect();
        let settle = (self.ring > 1)
            .then(|| {
                let delta: [u64; SETTLE_SITES] = std::array::from_fn(|i| b.sites.0[i].saturating_sub(a.sites.0[i]));
                // A poll is a fence that had already finished: no wait.
                let waits: u64 = (0..SETTLE_SITES).filter(|&i| self.site_names[i] != "poll").map(|i| delta[i]).sum();
                let top = (0..SETTLE_SITES)
                    .filter(|&i| self.site_names[i] != "poll" && delta[i] > 0)
                    .max_by_key(|&i| delta[i])
                    .map(|i| (self.site_names[i], delta[i] as f64 * 100.0 / waits.max(1) as f64));
                Settle {
                    per_present: per_frame(a.settle_n, b.settle_n),
                    ms_per_present: per_ms(a.settle_ns, b.settle_ns),
                    top,
                }
            })
            .filter(|s| s.per_present > 0.0 || s.top.is_some());
        let twin = self
            .twin_on
            .then(|| (b.twins_made, per_frame(a.twin_passes, b.twin_passes)))
            .filter(|&(made, passes)| made > 0 || passes > 0.0);
        Window {
            ms,
            fps: fps(ms),
            worst: times[times.len() - 1],
            low: fps(low),
            hitches,
            bars,
            busy,
            idle: (ms - busy).max(0.0),
            stages,
            gpu: per_ms(a.gpu_ns, b.gpu_ns),
            draws: per_frame(a.draws, b.draws),
            dispatches: per_frame(a.dispatches, b.dispatches),
            dropped: per_frame(a.dropped_draws, b.dropped_draws),
            unready: per_frame(a.unready, b.unready),
            read: per_frame(a.slots_read, b.slots_read),
            changed: per_frame(a.slots_changed, b.slots_changed),
            drop_rates,
            settle,
            twin,
            ..Window::default()
        }
    }
}

/// `TESSERA_HUD_SCALE`: a positive number, kept within 0.25..=4. `None` when unset or not such a number.
fn parse_scale(value: Option<&str>) -> Option<f64> {
    value
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.clamp(0.25, 4.0))
}

/// The font scale in halves (2 is scale 1, 4 is scale 2), so that the panel is about `TARGET_SHARE` of the window width
/// times `user`, never below scale 1 and never taller than 95 % of the window. Without `user` (`TESSERA_HUD_SCALE` unset)
/// the scale is a whole number, so every font pixel is the same size; with it the scale moves in steps of one half. An
/// unknown window size counts as 1280x720.
fn half_steps(window: (u32, u32), user: Option<f64>, cells: usize, rows: usize) -> usize {
    let (w, h) = if window.0 == 0 || window.1 == 0 { (1280.0, 720.0) } else { (f64::from(window.0), f64::from(window.1)) };
    let panel_at_one = 12.0 + cells as f64 * 8.0;
    let scale = TARGET_SHARE * w * user.unwrap_or(1.0) / panel_at_one;
    let (mut halves, step) = match user {
        Some(_) => ((scale * 2.0).round() as usize, 1),
        None => (scale.round() as usize * 2, 2),
    };
    halves = halves.clamp(2, 16);
    let height_at_one = 28.0 + rows as f64 * 11.0;
    while halves > 2 && height_at_one * halves as f64 / 2.0 > h * 0.95 {
        halves = (halves - step).max(2);
    }
    halves
}

/// `RUN` from the environment: printable ASCII, at most `RUN_CHARS` characters. Empty when unset.
fn run_name(value: Option<&str>) -> String {
    value
        .map(|v| v.trim().chars().filter(char::is_ascii_graphic).take(RUN_CHARS).collect())
        .unwrap_or_default()
}

/// `TESSERA_LIVE_SKIP`, as `live.rs` reads it: every n-th present is rendered.
fn skip_every(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1).max(1)
}

/// `TESSERA_FENCE_RING`, as `submit.rs` reads it: 2 or 3, otherwise 1.
fn ring_depth(value: Option<&str>) -> usize {
    match value.map(str::trim) {
        Some("2") => 2,
        Some("3") => 3,
        _ => 1,
    }
}

/// Short tags for the `TESSERA_*` switches that change behaviour and are set to a non-default value.
fn switch_tags(get: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let var = |name: &str| get(&format!("TESSERA_{name}")).map(|v| v.trim().to_string());
    let is = |name: &str, want: &str| var(name).as_deref() == Some(want);
    let mut tags = Vec::new();
    if is("DESC_ENSURE_DEDUP", "1") {
        tags.push("ensure_dedup".to_string());
    }
    if is("DEPTH_TWIN", "1") {
        tags.push("depth_twin".into());
    }
    if is("RECT_GS", "0") {
        tags.push("rect_gs=0".into());
    }
    if let Some(n) = var("STAGE_THREADS").and_then(|v| v.parse::<u64>().ok()).map(|n| n.clamp(1, 16)).filter(|&n| n > 1) {
        tags.push(format!("stage_thr={n}"));
    }
    let ring = ring_depth(var("FENCE_RING").as_deref());
    if ring > 1 {
        tags.push(format!("ring={ring}"));
    }
    if is("SIGNAL_SETTLE", "0") {
        tags.push("signal_settle=0".into());
    }
    let every = skip_every(var("LIVE_SKIP").as_deref());
    if every > 1 {
        let force = if is("LIVE_SKIP_FORCE", "copies") { "/copies" } else { "" };
        tags.push(format!("skip={every}{force}"));
    }
    if is("LIVE_CLASS_V", "1") {
        tags.push("class_v".into());
    }
    if is("LIVE_READBACK", "1") {
        tags.push("readback".into());
    }
    if is("A8_SWIZZLE", "0") {
        tags.push("a8_swizzle=0".into());
    }
    if is("POOL_XMEM", "1") {
        tags.push("pool".into());
    }
    tags
}

pub(super) struct LiveInfo<'a> {
    pub(super) render_size: Option<(u32, u32)>,
    /// The window's size in pixels, 0 when not known yet.
    pub(super) window: (u32, u32),
    pub(super) device: &'a str,
    pub(super) timestamped: bool,
    pub(super) textures: usize,
    pub(super) shared_pool: bool,
}

#[derive(Default)]
struct System {
    process: Option<f64>,
    machine: Option<f64>,
    rss: Option<u64>,
    private: Option<u64>,
    ram: Option<(u64, u64)>,
    vram: Option<(u64, u64)>,
}

#[cfg(feature = "window")]
#[derive(Default)]
struct ProcCpu {
    process: Option<(Instant, u64)>,
    machine: Option<(u64, u64)>,
}

#[cfg(feature = "window")]
impl ProcCpu {
    fn sample(&mut self, now: Instant) -> System {
        let process = std::fs::read_to_string("/proc/self/stat")
            .ok()
            .and_then(|s| process_ticks(&s));
        let machine = std::fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| machine_ticks(&s));
        let previous = std::mem::replace(&mut self.process, process.map(|ticks| (now, ticks)));
        let process = process.zip(previous).and_then(|(ticks, (then, previous))| {
            // SAFETY: sysconf reads process-wide constants.
            let (hz, cpus) = unsafe {
                (
                    libc::sysconf(libc::_SC_CLK_TCK),
                    libc::sysconf(libc::_SC_NPROCESSORS_ONLN),
                )
            };
            let elapsed = now.duration_since(then).as_secs_f64();
            (hz > 0 && cpus > 0 && elapsed > 0.0).then(|| {
                (ticks.saturating_sub(previous) as f64 * 100.0 / (elapsed * hz as f64 * cpus as f64)).min(100.0)
            })
        });
        let previous = std::mem::replace(&mut self.machine, machine);
        let machine = machine
            .zip(previous)
            .and_then(|((total, idle), (old_total, old_idle))| {
                let total = total.checked_sub(old_total)?;
                let active = total.saturating_sub(idle.saturating_sub(old_idle));
                (total > 0).then(|| percent(active, total))
            });
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        System {
            process,
            machine,
            rss: kib_field(&status, "VmRSS:"),
            // shortcut: RssAnon estimates resident private memory. It misses private file
            // pages and can count anonymous pages still shared after fork.
            private: kib_field(&status, "RssAnon:"),
            ram: kib_field(&meminfo, "MemTotal:")
                .zip(kib_field(&meminfo, "MemAvailable:"))
                .map(|(total, avail)| (total.saturating_sub(avail), total)),
            vram: None,
        }
    }
}

fn process_ticks(stat: &str) -> Option<u64> {
    // The parenthesised command name can contain spaces or closing parentheses.
    let fields = stat.rsplit_once(')')?.1.split_whitespace();
    let mut times = fields.skip(11);
    let user: u64 = times.next()?.parse().ok()?;
    let system: u64 = times.next()?.parse().ok()?;
    user.checked_add(system)
}

fn machine_ticks(stat: &str) -> Option<(u64, u64)> {
    let mut fields = stat.lines().next()?.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    // Guest time is already included in user/nice.
    let mut values = [0u64; 8];
    for value in &mut values {
        *value = fields.next()?.parse().ok()?;
    }
    Some((values.iter().sum(), values[3] + values[4]))
}

fn kib_field(contents: &str, name: &str) -> Option<u64> {
    contents.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.next()? != name {
            return None;
        }
        let kib: u64 = fields.next()?.parse().ok()?;
        kib.checked_mul(1024)
    })
}

#[cfg(feature = "window")]
fn device_memory(gpu: &tessera_pool::Gpu) -> (u64, u64) {
    use ash::vk;
    let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    let mut props = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
    // SAFETY: this physical device advertises the extension and both output structs are live.
    unsafe {
        gpu.instance
            .get_physical_device_memory_properties2(gpu.physical, &mut props)
    };
    let heaps = &props.memory_properties.memory_heaps[..props.memory_properties.memory_heap_count as usize];
    heaps
        .iter()
        .enumerate()
        .filter(|(_, heap)| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
        .fold((0, 0), |(used, limit), (i, _)| {
            (used + budget.heap_usage[i], limit + budget.heap_budget[i])
        })
}

type Colour = [u8; 3];
const TEXT: Colour = [236, 240, 246];
const DIM: Colour = [146, 154, 168];
const GREEN: Colour = [92, 222, 130];
const AMBER: Colour = [240, 190, 78];
const RED: Colour = [236, 86, 86];
const CYAN: Colour = [104, 206, 244];
const TRACK: Colour = [24, 27, 36];
const RULE: Colour = [62, 68, 84];

fn fps_colour(fps: f64) -> Colour {
    if fps >= 29.0 {
        GREEN
    } else if fps >= 20.0 {
        AMBER
    } else {
        RED
    }
}

fn ms_colour(ms: f64) -> Colour {
    if ms <= 34.5 {
        GREEN
    } else if ms <= 52.0 {
        AMBER
    } else {
        RED
    }
}

fn pct_colour(pct: f64, warn: f64, crit: f64) -> Colour {
    if pct >= crit {
        RED
    } else if pct >= warn {
        AMBER
    } else {
        GREEN
    }
}

fn count_colour(count: f64) -> Colour {
    if count == 0.0 { GREEN } else { AMBER }
}

fn percent(used: u64, total: u64) -> f64 {
    used as f64 * 100.0 / total.max(1) as f64
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

type Row = Vec<(String, Colour)>;


fn header(w: &Window, render_size: Option<(u32, u32)>) -> Row {
    let fps = if w.bars.is_empty() {
        "--".into()
    } else {
        format!("{:.1}", w.fps)
    };
    let ms = if w.bars.is_empty() {
        "--".into()
    } else {
        format!("{:.1}", w.ms)
    };
    let low = if w.bars.is_empty() {
        "--".into()
    } else {
        format!("{:.1}", w.low)
    };
    let mut row = Vec::new();
    if w.presents > 0 {
        row.push((format!("#{} ", w.presents), TEXT));
        if !w.run.is_empty() {
            row.push((format!("{} ", w.run), AMBER));
        }
    }
    row.extend([
        (format!("{fps} p/s  "), fps_colour(w.fps)),
        (format!("{ms} ms  "), ms_colour(w.ms)),
        (
            render_size.map_or_else(|| "--  ".into(), |(w, h)| format!("{w}x{h}  ")),
            CYAN,
        ),
        (format!("1% {low}  "), fps_colour(w.low)),
        (format!("Hitch {}", w.hitches), if w.hitches == 0 { GREEN } else { RED }),
    ]);
    row
}

fn load(value: Option<f64>, warn: f64, crit: f64) -> (String, Colour) {
    value.map_or_else(
        || ("--".into(), DIM),
        |v| (format!("{v:.0}%"), pct_colour(v, warn, crit)),
    )
}

fn mem_label(value: Option<u64>) -> String {
    value.map_or_else(|| "--".into(), |bytes| format!("{:.1} GiB", gib(bytes)))
}

fn mem_pair(label: &str, (used, total): (u64, u64), warn: f64, crit: f64) -> (String, Colour) {
    (
        format!("{label}{:.1}/{:.1} GiB", gib(used), gib(total)),
        pct_colour(percent(used, total), warn, crit),
    )
}

/// A per-present rate: one decimal below 10, none from 10.
fn rate(value: f64) -> String {
    if value >= 10.0 { format!("{value:.0}") } else { format!("{value:.1}") }
}

/// The name of a drop key as the panel shows it.
fn short_drop(name: &str) -> String {
    match name {
        "pipeline_unready" => "unready".into(),
        "indirect_topology_17" => "topo17".into(),
        "indirect_topology_18" => "topo18".into(),
        "indirect_topology_19" => "topo19".into(),
        other => other.strip_prefix("pipeline_").unwrap_or(other).replace('_', "-"),
    }
}

/// Drops per present split by cause: the three largest, then everything else (the `other` key included) as one
/// `other`. `None` when nothing dropped.
fn drops_text(rates: &[(&'static str, f64)]) -> Option<String> {
    let mut named: Vec<_> = rates.iter().filter(|(name, _)| *name != "other").collect();
    named.sort_by(|a, b| b.1.total_cmp(&a.1));
    let rest: f64 = named.iter().skip(3).map(|(_, r)| r).sum::<f64>()
        + rates.iter().filter(|(name, _)| *name == "other").map(|(_, r)| r).sum::<f64>();
    let mut parts: Vec<String> = named.iter().take(3).map(|(name, r)| format!("{} {}", short_drop(name), rate(*r))).collect();
    if rest >= 0.05 {
        parts.push(format!("other {}", rate(rest)));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Tags in lines of at most `width` characters, never splitting a tag.
fn wrap_tags(tags: &[String], width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for tag in tags {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + tag.chars().count() <= width => {
                line.push(' ');
                line.push_str(tag);
            }
            _ => lines.push(tag.clone()),
        }
    }
    lines
}

fn detail_rows(w: &Window, info: &LiveInfo<'_>, s: &System) -> Vec<Row> {
    let [copy, desc, record, fence, submit] = w.stages;
    let proc = load(s.process, 65.0, 85.0);
    let machine = load(s.machine, 75.0, 92.0);
    let mut rows = vec![
        vec![
            ("Frames ".into(), CYAN),
            (format!("{:.1} ms  ", w.ms), ms_colour(w.ms)),
            (format!("Worst {:.1} ms", w.worst), ms_colour(w.worst)),
        ],
        vec![
            ("  /p   ".into(), DIM),
            (format!("Draw {:.0}  Disp {:.0}", w.draws, w.dispatches), TEXT),
            (format!("  Drop {:.1}", w.dropped), count_colour(w.dropped)),
        ],
    ];
    if let Some(text) = drops_text(&w.drop_rates) {
        rows.push(vec![("Drop/p ".into(), CYAN), (text, AMBER)]);
    }
    rows.extend([
        vec![
            ("CPU    ".into(), CYAN),
            (format!("{:.1} busy {:.1} idle ms  ", w.busy, w.idle), ms_colour(w.busy)),
            (format!("Proc {}  ", proc.0), proc.1),
            (format!("Sys {}", machine.0), machine.1),
        ],
        vec![
            (" ms/p  ".into(), DIM),
            (format!("Copy {copy:.1} "), ms_colour(copy)),
            (format!("Desc {desc:.1} "), ms_colour(desc)),
            (format!("Rec {record:.1} "), ms_colour(record)),
            (format!("Fence {fence:.1} "), ms_colour(fence)),
            (format!("Sub {submit:.1}"), ms_colour(submit)),
        ],
        vec![("GPU    ".into(), CYAN), (info.device.into(), TEXT)],
        vec![
            ("       ".into(), DIM),
            if info.timestamped {
                (format!("{:.1} GPU ms", w.gpu), ms_colour(w.gpu))
            } else {
                ("-- GPU ms".into(), DIM)
            },
            (format!("  Fence {fence:.1} ms"), ms_colour(fence)),
            (format!("  Unready {:.1}", w.unready), count_colour(w.unready)),
        ],
        vec![
            ("Memory ".into(), CYAN),
            (
                format!("RSS {}  Private~ {}", mem_label(s.rss), mem_label(s.private)),
                TEXT,
            ),
        ],
        vec![
            ("       ".into(), DIM),
            s.ram
                .map_or_else(|| ("RAM --".into(), DIM), |ram| mem_pair("RAM ", ram, 80.0, 90.0)),
        ],
    ]);
    if let Some(vram) = s.vram {
        rows.push(vec![("       ".into(), DIM), mem_pair("VRAM ", vram, 80.0, 90.0)]);
    }
    let pool = if info.shared_pool { "on" } else { "off" };
    let changed = if w.read > 0.0 { format!(" {:.0}%", w.changed * 100.0 / w.read) } else { String::new() };
    rows.push(vec![
        ("Trans  ".into(), CYAN),
        (
            format!(
                "Tex alive {}  Slots R/C {:.0}/{:.0}{changed}  Pool {pool}",
                info.textures, w.read, w.changed
            ),
            TEXT,
        ),
    ]);
    if let Some((made, passes)) = w.twin {
        rows.push(vec![
            ("Twin   ".into(), CYAN),
            (format!("Made {made}  Passes/p {}", rate(passes)), TEXT),
        ]);
    }
    if let Some(settle) = &w.settle {
        let top = settle.top.map_or_else(String::new, |(site, share)| format!("  Top {site} {share:.0}%"));
        rows.push(vec![
            ("Ring   ".into(), CYAN),
            (format!("Settles/p {} ({:.1} ms){top}", rate(settle.per_present), settle.ms_per_present), TEXT),
        ]);
    }
    if let Some((every, rendered, skipped)) = w.skip {
        rows.push(vec![
            ("Skip   ".into(), CYAN),
            (format!("1/{every}  Rendered {rendered}  Skipped {skipped}"), TEXT),
        ]);
    }
    for (i, line) in wrap_tags(&w.switches, CELLS - 7).into_iter().enumerate() {
        rows.push(vec![(if i == 0 { "Switch " } else { "       " }.into(), CYAN), (line, DIM)]);
    }
    rows
}

pub(crate) struct Bitmap {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
    /// The font scale in halves: 2 draws a font pixel as one pixel, 3 as 1 or 2 in turn, 4 as two.
    halves: usize,
}

impl Bitmap {
    fn new(width: usize, height: usize, halves: usize) -> Self {
        Self {
            width: width as u32,
            height: height as u32,
            pixels: vec![0; width * height * 4],
            halves,
        }
    }

    /// A length in pixels: `v` at font scale 1 times the scale.
    fn s(&self, v: usize) -> usize {
        v * self.halves / 2
    }

    fn padding(&self) -> usize {
        self.s(6)
    }

    fn advance(&self) -> usize {
        self.s(8)
    }

    fn rect(&mut self, x: usize, y: usize, width: usize, height: usize, colour: Colour, alpha: u8) {
        let pixel = premultiply(colour, alpha);
        let pixels = self.pixels.as_chunks_mut::<4>().0;
        for row in pixels.chunks_exact_mut(self.width as usize).skip(y).take(height) {
            for dst in row.iter_mut().skip(x).take(width) {
                *dst = pixel;
            }
        }
    }

    fn glyph(&mut self, x: usize, y: usize, ch: char, colour: Colour) {
        for (row, bits) in glyph(ch).into_iter().enumerate() {
            for col in 0..8 {
                if bits & (1 << col) != 0 {
                    let (x0, x1) = (self.s(col), self.s(col + 1));
                    let (y0, y1) = (self.s(row), self.s(row + 1));
                    self.rect(x + x0, y + y0, x1 - x0, y1 - y0, colour, 250);
                }
            }
        }
    }

    fn row(&mut self, y: usize, row: &Row) {
        let (pad, advance) = (self.padding(), self.advance());
        let cells = (self.width as usize - 2 * pad) / advance;
        let chars = row
            .iter()
            .flat_map(|(text, colour)| text.chars().map(|ch| (ch, *colour)));
        let truncated = chars.clone().count() > cells;
        for (i, (ch, colour)) in chars.take(cells).enumerate() {
            let ch = if truncated && i >= cells - 3 { '.' } else { ch };
            self.glyph(pad + i * advance, y, ch, colour);
        }
    }

    fn rounded_backdrop(&mut self) {
        let (w, h) = (self.width as usize, self.height as usize);
        let radius = self.s(4) as f32;
        let pixels = self.pixels.as_chunks_mut::<4>().0;
        for (y, row) in pixels.chunks_exact_mut(w).enumerate() {
            let dy = radius - (y.min(h - y - 1) as f32 + 0.5);
            for (x, pixel) in row.iter_mut().enumerate() {
                let dx = radius - (x.min(w - x - 1) as f32 + 0.5);
                let sdf = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
                let coverage = (0.5 - sdf).clamp(0.0, 1.0);
                let border = (1.0 - (sdf + 0.75).abs()).max(0.0) * 0.55;
                let bg = [14.0, 16.0, 22.0];
                let edge = [107.0, 117.0, 143.0];
                let colour = std::array::from_fn(|i| (bg[i] + (edge[i] - bg[i]) * border) as u8);
                *pixel = premultiply(colour, (194.0 * coverage).round() as u8);
            }
        }
    }
}

fn premultiply([r, g, b]: Colour, a: u8) -> [u8; 4] {
    let mul = |c| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
    [mul(r), mul(g), mul(b), a]
}

fn rasterise(mode: Mode, w: &Window, info: &LiveInfo<'_>, system: &System, halves: usize) -> Bitmap {
    let rows = if mode == Mode::Full {
        detail_rows(w, info, system)
    } else {
        Vec::new()
    };
    let mut bitmap = Bitmap::new(0, 0, halves);
    let (pad, header_height, row_height) = (bitmap.padding(), bitmap.s(28), bitmap.s(11));
    let panel_width = 2 * pad + CELLS * bitmap.advance();
    bitmap = Bitmap::new(panel_width, header_height + rows.len() * row_height, halves);
    bitmap.rounded_backdrop();
    bitmap.row(pad, &header(w, info.render_size));
    let (x, y, height) = (pad, bitmap.s(17), bitmap.s(7));
    let bar_width = ((panel_width - 2 * pad) / GRAPH_BARS).max(1);
    let width = bar_width * GRAPH_BARS;
    bitmap.rect(x, y, width, height, TRACK, 220);
    bitmap.rect(x, y + height / 2, width, 1, RULE, 230);
    for (i, &ms) in w.bars.iter().enumerate() {
        let index = GRAPH_BARS - w.bars.len() + i;
        let bar = ((ms / 66.67 * height as f64).round() as usize).clamp(1, height);
        bitmap.rect(
            x + index * bar_width,
            y + height - bar,
            (bar_width - 1).max(1),
            bar,
            ms_colour(ms),
            250,
        );
    }
    for (i, row) in rows.iter().enumerate() {
        bitmap.row(header_height + i * row_height, row);
    }
    bitmap
}

fn glyph(ch: char) -> [u8; 8] {
    let code = if (' '..='~').contains(&ch) {
        ch as usize
    } else {
        b'?' as usize
    };
    FONT[code - b' ' as usize]
}

// Public domain. Daniel Hepper's font8x8_basic, based on the public-domain VGA
// glyphs by Marcel Sondaar and IBM. https://github.com/dhepper/font8x8
const FONT: [[u8; 8]; 95] = [
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // 20
    [0x18, 0x3C, 0x3C, 0x18, 0x18, 0x00, 0x18, 0x00], // 21
    [0x36, 0x36, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // 22
    [0x36, 0x36, 0x7F, 0x36, 0x7F, 0x36, 0x36, 0x00], // 23
    [0x0C, 0x3E, 0x03, 0x1E, 0x30, 0x1F, 0x0C, 0x00], // 24
    [0x00, 0x63, 0x33, 0x18, 0x0C, 0x66, 0x63, 0x00], // 25
    [0x1C, 0x36, 0x1C, 0x6E, 0x3B, 0x33, 0x6E, 0x00], // 26
    [0x06, 0x06, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00], // 27
    [0x18, 0x0C, 0x06, 0x06, 0x06, 0x0C, 0x18, 0x00], // 28
    [0x06, 0x0C, 0x18, 0x18, 0x18, 0x0C, 0x06, 0x00], // 29
    [0x00, 0x66, 0x3C, 0xFF, 0x3C, 0x66, 0x00, 0x00], // 2A
    [0x00, 0x0C, 0x0C, 0x3F, 0x0C, 0x0C, 0x00, 0x00], // 2B
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C, 0x06], // 2C
    [0x00, 0x00, 0x00, 0x3F, 0x00, 0x00, 0x00, 0x00], // 2D
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C, 0x00], // 2E
    [0x60, 0x30, 0x18, 0x0C, 0x06, 0x03, 0x01, 0x00], // 2F
    [0x3E, 0x63, 0x73, 0x7B, 0x6F, 0x67, 0x3E, 0x00], // 30
    [0x0C, 0x0E, 0x0C, 0x0C, 0x0C, 0x0C, 0x3F, 0x00], // 31
    [0x1E, 0x33, 0x30, 0x1C, 0x06, 0x33, 0x3F, 0x00], // 32
    [0x1E, 0x33, 0x30, 0x1C, 0x30, 0x33, 0x1E, 0x00], // 33
    [0x38, 0x3C, 0x36, 0x33, 0x7F, 0x30, 0x78, 0x00], // 34
    [0x3F, 0x03, 0x1F, 0x30, 0x30, 0x33, 0x1E, 0x00], // 35
    [0x1C, 0x06, 0x03, 0x1F, 0x33, 0x33, 0x1E, 0x00], // 36
    [0x3F, 0x33, 0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x00], // 37
    [0x1E, 0x33, 0x33, 0x1E, 0x33, 0x33, 0x1E, 0x00], // 38
    [0x1E, 0x33, 0x33, 0x3E, 0x30, 0x18, 0x0E, 0x00], // 39
    [0x00, 0x0C, 0x0C, 0x00, 0x00, 0x0C, 0x0C, 0x00], // 3A
    [0x00, 0x0C, 0x0C, 0x00, 0x00, 0x0C, 0x0C, 0x06], // 3B
    [0x18, 0x0C, 0x06, 0x03, 0x06, 0x0C, 0x18, 0x00], // 3C
    [0x00, 0x00, 0x3F, 0x00, 0x00, 0x3F, 0x00, 0x00], // 3D
    [0x06, 0x0C, 0x18, 0x30, 0x18, 0x0C, 0x06, 0x00], // 3E
    [0x1E, 0x33, 0x30, 0x18, 0x0C, 0x00, 0x0C, 0x00], // 3F
    [0x3E, 0x63, 0x7B, 0x7B, 0x7B, 0x03, 0x1E, 0x00], // 40
    [0x0C, 0x1E, 0x33, 0x33, 0x3F, 0x33, 0x33, 0x00], // 41
    [0x3F, 0x66, 0x66, 0x3E, 0x66, 0x66, 0x3F, 0x00], // 42
    [0x3C, 0x66, 0x03, 0x03, 0x03, 0x66, 0x3C, 0x00], // 43
    [0x1F, 0x36, 0x66, 0x66, 0x66, 0x36, 0x1F, 0x00], // 44
    [0x7F, 0x46, 0x16, 0x1E, 0x16, 0x46, 0x7F, 0x00], // 45
    [0x7F, 0x46, 0x16, 0x1E, 0x16, 0x06, 0x0F, 0x00], // 46
    [0x3C, 0x66, 0x03, 0x03, 0x73, 0x66, 0x7C, 0x00], // 47
    [0x33, 0x33, 0x33, 0x3F, 0x33, 0x33, 0x33, 0x00], // 48
    [0x1E, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x1E, 0x00], // 49
    [0x78, 0x30, 0x30, 0x30, 0x33, 0x33, 0x1E, 0x00], // 4A
    [0x67, 0x66, 0x36, 0x1E, 0x36, 0x66, 0x67, 0x00], // 4B
    [0x0F, 0x06, 0x06, 0x06, 0x46, 0x66, 0x7F, 0x00], // 4C
    [0x63, 0x77, 0x7F, 0x7F, 0x6B, 0x63, 0x63, 0x00], // 4D
    [0x63, 0x67, 0x6F, 0x7B, 0x73, 0x63, 0x63, 0x00], // 4E
    [0x1C, 0x36, 0x63, 0x63, 0x63, 0x36, 0x1C, 0x00], // 4F
    [0x3F, 0x66, 0x66, 0x3E, 0x06, 0x06, 0x0F, 0x00], // 50
    [0x1E, 0x33, 0x33, 0x33, 0x3B, 0x1E, 0x38, 0x00], // 51
    [0x3F, 0x66, 0x66, 0x3E, 0x36, 0x66, 0x67, 0x00], // 52
    [0x1E, 0x33, 0x07, 0x0E, 0x38, 0x33, 0x1E, 0x00], // 53
    [0x3F, 0x2D, 0x0C, 0x0C, 0x0C, 0x0C, 0x1E, 0x00], // 54
    [0x33, 0x33, 0x33, 0x33, 0x33, 0x33, 0x3F, 0x00], // 55
    [0x33, 0x33, 0x33, 0x33, 0x33, 0x1E, 0x0C, 0x00], // 56
    [0x63, 0x63, 0x63, 0x6B, 0x7F, 0x77, 0x63, 0x00], // 57
    [0x63, 0x63, 0x36, 0x1C, 0x1C, 0x36, 0x63, 0x00], // 58
    [0x33, 0x33, 0x33, 0x1E, 0x0C, 0x0C, 0x1E, 0x00], // 59
    [0x7F, 0x63, 0x31, 0x18, 0x4C, 0x66, 0x7F, 0x00], // 5A
    [0x1E, 0x06, 0x06, 0x06, 0x06, 0x06, 0x1E, 0x00], // 5B
    [0x03, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x40, 0x00], // 5C
    [0x1E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x1E, 0x00], // 5D
    [0x08, 0x1C, 0x36, 0x63, 0x00, 0x00, 0x00, 0x00], // 5E
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF], // 5F
    [0x0C, 0x0C, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00], // 60
    [0x00, 0x00, 0x1E, 0x30, 0x3E, 0x33, 0x6E, 0x00], // 61
    [0x07, 0x06, 0x06, 0x3E, 0x66, 0x66, 0x3B, 0x00], // 62
    [0x00, 0x00, 0x1E, 0x33, 0x03, 0x33, 0x1E, 0x00], // 63
    [0x38, 0x30, 0x30, 0x3e, 0x33, 0x33, 0x6E, 0x00], // 64
    [0x00, 0x00, 0x1E, 0x33, 0x3f, 0x03, 0x1E, 0x00], // 65
    [0x1C, 0x36, 0x06, 0x0f, 0x06, 0x06, 0x0F, 0x00], // 66
    [0x00, 0x00, 0x6E, 0x33, 0x33, 0x3E, 0x30, 0x1F], // 67
    [0x07, 0x06, 0x36, 0x6E, 0x66, 0x66, 0x67, 0x00], // 68
    [0x0C, 0x00, 0x0E, 0x0C, 0x0C, 0x0C, 0x1E, 0x00], // 69
    [0x30, 0x00, 0x30, 0x30, 0x30, 0x33, 0x33, 0x1E], // 6A
    [0x07, 0x06, 0x66, 0x36, 0x1E, 0x36, 0x67, 0x00], // 6B
    [0x0E, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x1E, 0x00], // 6C
    [0x00, 0x00, 0x33, 0x7F, 0x7F, 0x6B, 0x63, 0x00], // 6D
    [0x00, 0x00, 0x1F, 0x33, 0x33, 0x33, 0x33, 0x00], // 6E
    [0x00, 0x00, 0x1E, 0x33, 0x33, 0x33, 0x1E, 0x00], // 6F
    [0x00, 0x00, 0x3B, 0x66, 0x66, 0x3E, 0x06, 0x0F], // 70
    [0x00, 0x00, 0x6E, 0x33, 0x33, 0x3E, 0x30, 0x78], // 71
    [0x00, 0x00, 0x3B, 0x6E, 0x66, 0x06, 0x0F, 0x00], // 72
    [0x00, 0x00, 0x3E, 0x03, 0x1E, 0x30, 0x1F, 0x00], // 73
    [0x08, 0x0C, 0x3E, 0x0C, 0x0C, 0x2C, 0x18, 0x00], // 74
    [0x00, 0x00, 0x33, 0x33, 0x33, 0x33, 0x6E, 0x00], // 75
    [0x00, 0x00, 0x33, 0x33, 0x33, 0x1E, 0x0C, 0x00], // 76
    [0x00, 0x00, 0x63, 0x6B, 0x7F, 0x7F, 0x36, 0x00], // 77
    [0x00, 0x00, 0x63, 0x36, 0x1C, 0x36, 0x63, 0x00], // 78
    [0x00, 0x00, 0x33, 0x33, 0x33, 0x3E, 0x30, 0x1F], // 79
    [0x00, 0x00, 0x3F, 0x19, 0x0C, 0x26, 0x3F, 0x00], // 7A
    [0x38, 0x0C, 0x0C, 0x07, 0x0C, 0x0C, 0x38, 0x00], // 7B
    [0x18, 0x18, 0x18, 0x00, 0x18, 0x18, 0x18, 0x00], // 7C
    [0x07, 0x0C, 0x0C, 0x38, 0x0C, 0x0C, 0x07, 0x00], // 7D
    [0x6E, 0x3B, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // 7E
];

#[cfg(test)]
mod tests {
    use super::*;

    fn as_text(row: &Row) -> String {
        row.iter().map(|(text, _)| text.as_str()).collect()
    }

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).to_string())
    }

    const SITES: [&str; SETTLE_SITES] = [
        "reuse", "stage_write", "mirror_write", "mirror_read", "descriptors", "tex_upload", "sparse_bind", "readback",
        "release", "signal", "shutdown", "poll",
    ];

    fn info() -> LiveInfo<'static> {
        LiveInfo {
            render_size: Some((1280, 720)),
            window: (1650, 1140),
            device: "Test GPU",
            timestamped: true,
            textures: 123,
            shared_pool: true,
        }
    }

    #[test]
    fn the_bitmap_font_covers_printable_ascii() {
        assert_eq!(glyph(' '), [0; 8]);
        for ch in '!'..='~' {
            assert_ne!(glyph(ch), [0; 8], "{ch}");
        }
        assert_eq!(glyph('é'), glyph('?'));
    }

    #[test]
    fn a_known_string_lights_the_expected_pixels() {
        // Four halves is font scale 2: each font pixel is 2x2 pixels, padding 12.
        let mut bitmap = Bitmap::new(64, 32, 4);
        bitmap.row(2, &vec![("A!".into(), [255, 0, 0])]);
        let lit: Vec<_> = bitmap
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, pixel)| (i / 64 == 2 && pixel[3] != 0).then_some((i % 64, pixel)))
            .collect();
        assert_eq!(lit, [16, 17, 18, 19, 34, 35, 36, 37].map(|x| (x, &[250, 0, 0, 250])));
        assert_eq!(&bitmap.pixels[4 * (3 * 64 + 16)..][..4], &[250, 0, 0, 250]);
        assert_eq!(&bitmap.pixels[4 * (3 * 64 + 14)..][..4], &[0, 0, 0, 0]);
        assert_eq!(&bitmap.pixels[4 * (4 * 64 + 14)..][..4], &[250, 0, 0, 250]);
    }

    #[test]
    fn a_half_step_scale_draws_font_pixels_one_and_two_pixels_wide_in_turn() {
        // Three halves is scale 1.5: columns 0..4 start at 0, 1, 3, 4, 6 (padding 9, advance 12).
        let bitmap = Bitmap::new(1, 1, 3);
        assert_eq!([0, 1, 2, 3, 4].map(|c| bitmap.s(c)), [0, 1, 3, 4, 6]);
        assert_eq!((bitmap.padding(), bitmap.advance()), (9, 12));
    }

    #[test]
    fn interval_window_keeps_240_samples_and_only_counts_hitches_over_80_ms() {
        let mut hud = HudStats::new(Some("full")).unwrap();
        let mut now = Instant::now();
        hud.record(now, Counters::default());
        now += Duration::from_secs(1);
        hud.record(
            now,
            Counters {
                fence_in_copy_ns: 123_000_000,
                ..Counters::default()
            },
        );
        for i in 1..=240 {
            let ms = match i {
                237 => 80,
                238 => 81,
                239 => 100,
                240 => 120,
                _ => 20,
            };
            now += Duration::from_millis(ms);
            hud.record(
                now,
                Counters {
                    busy_ns: i * 5_000_000,
                    stage_ns: [
                        i * 2_000_000,
                        i * 1_000_000,
                        i * 1_000_000,
                        i * 1_000_000,
                        i * 1_000_000,
                    ],
                    fence_in_copy_ns: 123_000_000 + i * 1_000_000,
                    gpu_ns: i * 6_000_000,
                    draws: i * 100,
                    dispatches: i * 4,
                    dropped_draws: i * 3,
                    unready: i * 2,
                    slots_read: i * 30,
                    slots_changed: i * 15,
                    ..Counters::default()
                },
            );
        }
        let w = hud.window();
        let ms = (236.0 * 20.0 + 80.0 + 81.0 + 100.0 + 120.0) / 240.0;
        assert!((w.ms - ms).abs() < 1e-10);
        assert!((w.fps - 1000.0 / ms).abs() < 1e-10);
        assert!((w.low - 1000.0 / 81.0).abs() < 1e-10);
        assert_eq!(w.hitches, 3);
        assert_eq!(w.worst, 120.0);
        assert_eq!(w.bars.len(), GRAPH_BARS);
        assert_eq!(w.bars[109], 120.0);
        assert_eq!(w.stages, [1.0; 5]);
        assert!((w.idle - (ms - 5.0)).abs() < 1e-10);
        assert_eq!(
            [
                w.busy,
                w.gpu,
                w.draws,
                w.dispatches,
                w.dropped,
                w.unready,
                w.read,
                w.changed
            ],
            [5.0, 6.0, 100.0, 4.0, 3.0, 2.0, 30.0, 15.0]
        );
        assert_eq!(w.presents, 242);
        assert!(w.drop_rates.is_empty() && w.settle.is_none() && w.twin.is_none() && w.skip.is_none());
    }

    #[test]
    fn unset_and_zero_construct_no_hud_and_refreshes_are_at_least_250_ms_apart() {
        assert!(HudStats::new(None).is_none());
        assert!(HudStats::new(Some("0")).is_none());
        assert!(HudStats::new(Some("no")).is_none());
        let now = Instant::now();
        let mut hud = HudStats::new(Some("compact")).unwrap();
        assert!(!hud.full());
        assert!(HudStats::new(Some("full")).unwrap().full());
        assert!(hud.record(now, Counters::default()));
        hud.last_paint = Some(now);
        assert!(!hud.record(now + Duration::from_millis(249), Counters::default()));
        assert!(hud.record(now + Duration::from_millis(250), Counters::default()));
    }

    #[test]
    fn scale_is_whole_by_default_and_moves_in_half_steps_with_hud_scale() {
        let pick = |w, h, user| half_steps((w, h), user, CELLS, MAX_ROWS);
        // 1650x1140: the panel is 508 px at scale 1 and 40 % of 1650 is 660 px, 1.3 times that. Default: scale 1.
        assert_eq!(pick(1650, 1140, None), 2);
        assert_eq!(pick(2560, 1440, None), 4);
        assert_eq!(pick(3840, 2160, None), 6);
        // Never below scale 1; an unknown window counts as 1280x720.
        assert_eq!(pick(100, 100, None), 2);
        assert_eq!(pick(0, 0, None), 2);
        assert_eq!(pick(1650, 600, None), 2);
        // TESSERA_HUD_SCALE moves the scale in half steps.
        assert_eq!(pick(1650, 1140, Some(0.5)), 2);
        assert_eq!(pick(1650, 1140, Some(1.0)), 3);
        assert_eq!(pick(1650, 1140, Some(1.5)), 4);
        assert_eq!(pick(1650, 1140, Some(2.0)), 5);
        // A low window caps the height: 292 px at scale 1 times the scale stays within 95 % of 600.
        assert_eq!(pick(1650, 600, Some(2.0)), 3);
        assert_eq!(pick(3840, 700, None), 4);
        // The default panel at 1650 is 508 px wide, 31 % of the window.
        let width = |halves: usize| 12 * halves / 2 + CELLS * 4 * halves;
        assert!((width(2) as f64 / 1650.0 - 0.31).abs() < 0.01);
        assert_eq!(parse_scale(None), None);
        assert_eq!(parse_scale(Some(" 0.5 ")), Some(0.5));
        assert_eq!(parse_scale(Some("9")), Some(4.0));
        for bad in ["0", "-2", "big", "NaN"] {
            assert_eq!(parse_scale(Some(bad)), None, "{bad}");
        }
        let mut hud = HudStats::new(Some("full")).unwrap();
        hud.configure(&env(&[("TESSERA_HUD_SCALE", "1.5")]));
        assert_eq!(hud.user_scale, Some(1.5));
        hud.configure(&env(&[]));
        assert_eq!(hud.user_scale, None);
    }

    #[test]
    fn the_switches_row_comes_from_a_fake_environment() {
        let all = [
            ("TESSERA_DESC_ENSURE_DEDUP", "1"),
            ("TESSERA_DEPTH_TWIN", "1"),
            ("TESSERA_RECT_GS", "0"),
            ("TESSERA_STAGE_THREADS", "4"),
            ("TESSERA_FENCE_RING", "2"),
            ("TESSERA_SIGNAL_SETTLE", "0"),
            ("TESSERA_LIVE_SKIP", "3"),
            ("TESSERA_LIVE_SKIP_FORCE", "copies"),
            ("TESSERA_LIVE_CLASS_V", "1"),
            ("TESSERA_LIVE_READBACK", "1"),
            ("TESSERA_A8_SWIZZLE", "0"),
            ("TESSERA_POOL_XMEM", "1"),
        ];
        let tags = switch_tags(&env(&all));
        assert_eq!(
            tags,
            [
                "ensure_dedup", "depth_twin", "rect_gs=0", "stage_thr=4", "ring=2", "signal_settle=0", "skip=3/copies",
                "class_v", "readback", "a8_swizzle=0", "pool"
            ]
        );
        // Values that equal the defaults add nothing.
        let defaults = [
            ("TESSERA_DESC_ENSURE_DEDUP", "0"),
            ("TESSERA_DEPTH_TWIN", "0"),
            ("TESSERA_RECT_GS", "1"),
            ("TESSERA_STAGE_THREADS", "1"),
            ("TESSERA_FENCE_RING", "1"),
            ("TESSERA_SIGNAL_SETTLE", "1"),
            ("TESSERA_LIVE_SKIP", "1"),
            ("TESSERA_LIVE_SKIP_FORCE", "copies"),
            ("TESSERA_A8_SWIZZLE", "1"),
            ("RUN", "x"),
        ];
        assert!(switch_tags(&env(&defaults)).is_empty());
        assert_eq!(switch_tags(&env(&[("TESSERA_LIVE_SKIP", "5")])), ["skip=5"]);
        // The row wraps at the cell width without splitting a tag.
        let lines = wrap_tags(&tags, 30);
        assert!(lines.len() > 1 && lines.iter().all(|l| l.chars().count() <= 30), "{lines:?}");
        assert_eq!(lines.join(" "), tags.join(" "));
        assert!(wrap_tags(&[], 30).is_empty());
    }

    #[test]
    fn the_run_name_is_short_printable_ascii_or_nothing() {
        assert_eq!(run_name(None), "");
        assert_eq!(run_name(Some("  run24\n")), "run24");
        assert_eq!(run_name(Some("abcdefghij")), "abcdefg");
        assert_eq!(run_name(Some("ru n")), "run");
    }

    #[test]
    fn drops_split_by_reason_and_hide_when_empty() {
        assert_eq!(
            drops_text(&[("pipeline_unready", 114.0), ("indirect_topology_17", 0.4), ("other", 5.0)]).unwrap(),
            "unready 114 topo17 0.4 other 5.0"
        );
        // More than three reasons: the rest and `other` merge.
        assert_eq!(
            drops_text(&[("a", 1.0), ("b", 2.0), ("c", 3.0), ("d", 4.0), ("other", 1.0)]).unwrap(),
            "d 4.0 c 3.0 b 2.0 other 2.0"
        );
        assert_eq!(drops_text(&[("mesh_pipeline_unresolved", 2.0)]).unwrap(), "mesh-pipeline-unresolved 2.0");
        assert_eq!(drops_text(&[]), None);
        assert_eq!(short_drop("pipeline_failed"), "failed");
        assert_eq!(short_drop("indirect_topology_19"), "topo19");
    }

    #[test]
    fn extra_rows_come_from_the_counters_and_a_drained_drop_counter_does_not_go_negative() {
        let mut hud = HudStats::new(Some("full")).unwrap();
        hud.configure(&env(&[
            ("RUN", "run24"),
            ("TESSERA_DEPTH_TWIN", "1"),
            ("TESSERA_FENCE_RING", "2"),
            ("TESSERA_LIVE_SKIP", "3"),
        ]));
        let mut names = ["other"; DROP_KEYS];
        names[0] = "pipeline_unready";
        names[1] = "indirect_topology_17";
        hud.set_names(names, SITES);
        let at = |drop: u64, twin_made: u64, passes: u64, settle_n: u64, settle_ns: u64, sites: [u64; 3]| {
            let mut c = Counters { twins_made: twin_made, twin_passes: passes, settle_n, settle_ns, ..Counters::default() };
            c.drops.0[0] = drop;
            c.sites.0[9] = sites[0];
            c.sites.0[0] = sites[1];
            c.sites.0[11] = sites[2];
            c
        };
        let now = Instant::now();
        hud.record(now, at(100, 7, 0, 0, 0, [0, 0, 0]));
        hud.record(now + Duration::from_millis(30), at(160, 12, 30, 2, 3_000_000, [60, 20, 500]));
        // The period line drained the counter: the next read starts again, at 6.
        hud.record(now + Duration::from_millis(60), at(6, 12, 30, 2, 3_000_000, [60, 20, 500]));
        let w = hud.window();
        assert_eq!(w.drop_rates, [("pipeline_unready", 33.0)]);
        assert_eq!(w.presents, 7);
        assert_eq!(w.skip, Some((3, 3, 4)));
        // Over the window the twin made 12 in all and ran 30 passes in 2 intervals.
        assert_eq!(w.twin, Some((12, 15.0)));
        // Polls are no waits: signal is 60 of 80.
        let settle = w.settle.as_ref().unwrap();
        assert_eq!((settle.per_present, settle.top), (1.0, Some(("signal", 75.0))));
        let rows: Vec<_> = detail_rows(&w, &info(), &System::default()).iter().map(as_text).collect();
        assert!(rows.contains(&"Drop/p unready 33".to_string()), "{rows:?}");
        assert!(rows.contains(&"Twin   Made 12  Passes/p 15".to_string()), "{rows:?}");
        assert!(rows.contains(&"Ring   Settles/p 1.0 (1.5 ms)  Top signal 75%".to_string()), "{rows:?}");
        assert!(rows.contains(&"Skip   1/3  Rendered 3  Skipped 4".to_string()), "{rows:?}");
        assert!(rows.contains(&"Switch depth_twin ring=2 skip=3".to_string()), "{rows:?}");
        assert_eq!(rows.len(), 9 + 5);
    }

    #[test]
    fn rows_without_data_are_hidden() {
        let mut hud = HudStats::new(Some("full")).unwrap();
        // Twin and ring switches on, but nothing counted: no rows.
        hud.configure(&env(&[("TESSERA_DEPTH_TWIN", "1"), ("TESSERA_FENCE_RING", "3")]));
        let now = Instant::now();
        hud.record(now, Counters::default());
        hud.record(now + Duration::from_millis(30), Counters::default());
        let w = hud.interval();
        assert!(w.twin.is_none() && w.settle.is_none() && w.skip.is_none() && w.drop_rates.is_empty());
        let rows: Vec<_> = detail_rows(&w, &info(), &System::default()).iter().map(as_text).collect();
        assert_eq!(rows.len(), 9);
        for label in ["Drop/p", "Twin", "Ring", "Skip", "Switch"] {
            assert!(!rows.iter().any(|r| r.starts_with(label)), "{label}");
        }
        // With the switches off, counted twins and settles are not shown.
        let mut off = HudStats::new(Some("full")).unwrap();
        off.record(now, Counters::default());
        off.record(now + Duration::from_millis(30), Counters { twins_made: 3, twin_passes: 9, settle_n: 4, ..Counters::default() });
        let w = off.window();
        assert!(w.twin.is_none() && w.settle.is_none() && w.skip.is_none());
        // No presents, no tag in the header.
        assert_eq!(as_text(&header(&Window::default(), None)), "-- p/s  -- ms  --  1% --  Hitch 0");
    }

    #[test]
    fn full_and_compact_format_the_requested_rows() {
        let w = Window {
            presents: 1234,
            run: "run24".into(),
            switches: vec!["depth_twin".into(), "ring=2".into()],
            ms: 25.0,
            fps: 40.0,
            worst: 81.0,
            low: 12.3,
            hitches: 1,
            bars: vec![25.0],
            busy: 8.0,
            idle: 17.0,
            stages: [2.0, 3.0, 4.0, 5.0, 6.0],
            gpu: 7.0,
            draws: 123.0,
            dispatches: 32.0,
            dropped: 1.0,
            unready: 2.0,
            read: 42.0,
            changed: 14.0,
            drop_rates: vec![("pipeline_unready", 114.0)],
            ..Window::default()
        };
        let info = info();
        let g = 1 << 30;
        let mut system = System {
            process: Some(50.0),
            machine: Some(76.0),
            rss: Some(2 * g),
            private: Some(g),
            ram: Some((8 * g, 16 * g)),
            vram: Some((8 * g, 10 * g)),
        };
        assert_eq!(
            as_text(&header(&w, info.render_size)),
            "#1234 run24 40.0 p/s  25.0 ms  1280x720  1% 12.3  Hitch 1"
        );
        let rows = detail_rows(&w, &info, &system);
        assert_eq!(
            rows.iter().map(as_text).collect::<Vec<_>>(),
            [
                "Frames 25.0 ms  Worst 81.0 ms",
                "  /p   Draw 123  Disp 32  Drop 1.0",
                "Drop/p unready 114",
                "CPU    8.0 busy 17.0 idle ms  Proc 50%  Sys 76%",
                " ms/p  Copy 2.0 Desc 3.0 Rec 4.0 Fence 5.0 Sub 6.0",
                "GPU    Test GPU",
                "       7.0 GPU ms  Fence 5.0 ms  Unready 2.0",
                "Memory RSS 2.0 GiB  Private~ 1.0 GiB",
                "       RAM 8.0/16.0 GiB",
                "       VRAM 8.0/10.0 GiB",
                "Trans  Tex alive 123  Slots R/C 42/14 33%  Pool on",
                "Switch depth_twin ring=2",
            ]
        );
        let compact = rasterise(Mode::Compact, &w, &info, &system, 4);
        let full = rasterise(Mode::Full, &w, &info, &system, 4);
        let panel_width = 2 * 12 + CELLS * 16;
        assert_eq!((compact.width as usize, full.width as usize), (panel_width, panel_width));
        assert_eq!(compact.height, 56);
        assert_eq!(full.height, compact.height + (12 * 22) as u32);
        assert_eq!(&compact.pixels[..4], &[0, 0, 0, 0]);
        assert_eq!(compact.pixels[4 * (panel_width * 5 + 30) + 3], 194);
        // At the scale picked for a 1650x1140 window the panel is drawn 1:1, 31 % of the width.
        let picked = rasterise(Mode::Full, &w, &info, &system, half_steps(info.window, None, CELLS, MAX_ROWS));
        assert_eq!(picked.width as usize, 12 + CELLS * 8);
        system.vram = None;
        assert_eq!(detail_rows(&w, &info, &system).len(), 11);
    }

    #[test]
    fn reads_proc_fields_without_counting_guest_ticks_twice() {
        assert_eq!(
            process_ticks("100 (odd ) cmd) S 1 2 3 4 5 6 7 8 9 10 13 29 16"),
            Some(42)
        );
        assert_eq!(process_ticks("100 (short) S"), None);
        assert_eq!(
            machine_ticks("cpu  100 0 40 233 27 5 5 0 21 0\ncpu0 0"),
            Some((410, 260))
        );
        assert_eq!(kib_field("VmRSS: 1 kB\nRssAnon: 2 kB\n", "RssAnon:"), Some(2048));
    }
}
