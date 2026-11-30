//! `tessera-replay`: plays a recorded trace through `tessera-render` and reports, per frame, what the
//! renderer did and what it cost (roadmap M3).
//!
//! Without the `dxil-spirv` feature the replay still rebuilds the pool, applies memory, translates lists
//! and mirrors descriptors, but no pipeline can be built, so every draw is counted as dropped.

mod pipeline_tool;
mod shader_tool;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tessera_proto::PageClass;
use tessera_render::png::write_image;
use tessera_render::replay::{ReplayOptions, Replayer, RunReport};
use tessera_render::stats::FrameReport;

const HELP: &str = "\
tessera-replay: play a recorded trace through tessera-render

usage:
  tessera-replay <trace> [options]
  tessera-replay pipelines <trace> [--count n|0] [--threads n] [--batch n] [--data-dir d]
                       build Vulkan pipelines from the trace's definitions (shaders from the cache of the
                       `shaders` command) and report what was created and what failed
  tessera-replay shaders <trace> [--threads n] [--runs n] [--validate] [--write-cache] [--data-dir d]
                       convert every shader container of the trace and report counts and timings
  tessera-replay --help

environment:
  TESSERA_DRY=1        CPU-only check of every draw and dispatch against the host descriptor buffer sizes; makes no
                       Vulkan device (see tessera-render/src/dry.rs for TESSERA_DRY_* settings)

options:
  --image <dir>        write the presented image of every frame to <dir> (PNG for RGBA8)
  --load <n>           run n busy threads beside the replay (about n CPU-seconds a second)
  --data-dir <dir>     where converted shaders are kept (default: $TESSERA_DATA_DIR/shaders, else the
                       system temporary directory)
  --class <s|v>        pool class of every page (default s)
  --addr-offset        do not try the title's own addresses; use an offset
  --threads <n>        pipeline build threads (default 4)
  --frame1             stop at the first present and write every target written so far as PNG to
                       $TESSERA_DATA_DIR/frame1 (same as --frames 0 --dump-targets frame1)
  --frames <n>         stop after n frames
  --pool-gib <g>       gibibytes of class S pool memory (default 4.5; pages get pool memory only when data
                       or a GPU write needs them)
  --pool-v-gib <g>     gibibytes of class V pool memory with --class v (default 3)
  --dump-targets <dir> after the last submission write every render and depth target that was drawn to as
                       a PNG under <dir> (relative paths go under $TESSERA_DATA_DIR)
  --check-scene <name> compare the images with the synthetic scene <name> (needs a trace made by
                       `tessera-trace synth --scene <name>`); exit 1 when a pixel differs

A relative <trace> is looked up under $TESSERA_DATA_DIR when it does not exist here. Traces hold game
data and live outside the repository. Times are CPU milliseconds of the thread (a machine under load
does not inflate them as it inflates wall time) unless marked wall.
";

struct Args {
    trace: PathBuf,
    image_dir: Option<PathBuf>,
    check_scene: Option<String>,
    opts: ReplayOptions,
}

fn resolve(arg: &str) -> PathBuf {
    let p = Path::new(arg);
    match (p.is_relative(), std::env::var_os("TESSERA_DATA_DIR")) {
        (true, Some(dir)) if !p.exists() => Path::new(&dir).join(p),
        _ => p.to_path_buf(),
    }
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut trace = None;
    let mut image_dir = None;
    let mut check_scene = None;
    let mut opts = ReplayOptions::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "--image" => {
                image_dir = Some(PathBuf::from(value("--image")?));
                opts.images = true;
            }
            "--load" => opts.load = value("--load")?.parse().map_err(|_| "--load needs a number")?,
            "--data-dir" => opts.data_dir = Some(PathBuf::from(value("--data-dir")?)),
            "--class" => {
                opts.class = match value("--class")?.as_str() {
                    "s" | "S" => PageClass::S,
                    "v" | "V" => PageClass::V,
                    o => return Err(format!("--class takes s or v, not {o:?}")),
                }
            }
            "--addr-offset" => opts.force_addr_offset = true,
            "--threads" => opts.pipeline_threads = value("--threads")?.parse().map_err(|_| "--threads needs a number")?,
            "--pool-gib" => opts.pool_s_gib = value("--pool-gib")?.parse().map_err(|_| "--pool-gib needs a number")?,
            "--pool-v-gib" => opts.pool_v_gib = value("--pool-v-gib")?.parse().map_err(|_| "--pool-v-gib needs a number")?,
            "--dump-targets" => {
                let d = PathBuf::from(value("--dump-targets")?);
                opts.dump_targets = Some(if d.is_relative() { std::env::var_os("TESSERA_DATA_DIR").map_or(d.clone(), |b| PathBuf::from(b).join(&d)) } else { d });
            }
            "--frame1" => {
                // Everything up to the first present, then every target written, as PNG, under $TESSERA_DATA_DIR/frame1.
                opts.max_frames = Some(0);
                let base = std::env::var_os("TESSERA_DATA_DIR").map(PathBuf::from).ok_or("--frame1 needs TESSERA_DATA_DIR")?;
                opts.dump_targets = Some(base.join("frame1"));
            }
            "--frames" => opts.max_frames = Some(value("--frames")?.parse().map_err(|_| "--frames needs a number")?),
            "--check-scene" => {
                check_scene = Some(value("--check-scene")?);
                opts.images = true;
            }
            f if !f.starts_with('-') && trace.is_none() => trace = Some(resolve(f)),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(Args { trace: trace.ok_or("a trace file is needed")?, image_dir, check_scene, opts })
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

fn print_frame(f: &FrameReport) {
    let s = f.stats.get();
    let c = &f.replay_cpu;
    let w = &f.worker_cpu;
    let calls = s.records.max(1);
    println!(
        "frame {:>2}: {} recordings, {} list calls, {} draws, {} dispatches ({} issued, {} dropped), {} submissions, {} barriers, {} render passes",
        f.index, s.recordings, s.records, s.draws, s.dispatches, s.issued, s.dropped, s.submissions, s.barriers, s.render_passes
    );
    println!(
        "  replay thread cpu ms: decode {:.2} translate {:.2} descriptors {:.2} pipelines {:.2} textures {:.2} submit {:.2} memory {:.2} objects {:.2}   (trace io {:.2})",
        ms(c.decode), ms(c.translate), ms(c.descriptors), ms(c.pipelines), ms(c.textures), ms(c.submit), ms(c.memory), ms(c.objects), ms(c.io)
    );
    println!(
        "  worker threads cpu ms (summed): pipelines {:.2}   all threads total {:.2}   per list call {:.3} us (decode + translate)",
        ms(w.pipelines),
        ms(c.total() - c.io + w.total()),
        (c.decode + c.translate) as f64 / 1000.0 / calls as f64
    );
    let d = &f.descriptors;
    println!(
        "  descriptors: {} heaps, {} slots compared, {} changed, {} records rewritten, {} cleared, {} unsupported, {:.3} ms",
        d.heaps, d.slots_compared, d.slots_changed, d.records_rewritten, d.slots_cleared, d.records_unsupported, ms(d.ns)
    );
    println!(
        "  gpu busy {:.3} ms (sum over {} submissions of end stamp minus start stamp, {} untimed; period applied); span first start to last end {:.3} ms (includes idle gaps between submissions); fence wall sum {:.3} ms (vkQueueSubmit returned to fence signalled); frame wall {:.2} ms, pipeline waits {} ({:.3} ms wall)",
        ms(f.gpu_ns),
        f.gpu_timed,
        f.gpu_untimed,
        ms(f.gpu_span_ns),
        ms(f.gpu_wait_ns),
        ms(f.wall_ns),
        s.pipeline_waits,
        ms(s.pipeline_wait_ns)
    );
    println!(
        "  indirect clamp: {} batches carrying {} commands, {} single clamps (a barrier pair and a pass split each), {} clamp dispatches",
        s.clamp_batches, s.clamp_batched_cmds, s.clamp_single, s.clamp_dispatches
    );
    let unimpl = s.unimplemented();
    if !unimpl.is_empty() || s.execute_indirect > 0 {
        let list: Vec<String> = unimpl.iter().map(|(o, n)| format!("{} x{n}", o.name())).collect();
        println!("  counted, not translated: {} (ExecuteIndirect: {})", list.join(", "), s.execute_indirect);
    }
    let ign = s.ignored_by_opcode();
    if !ign.is_empty() {
        let list: Vec<String> = ign.iter().map(|(o, n)| format!("{} x{n}", o.name())).collect();
        println!("  ignored (no host meaning): {}", list.join(", "));
    }
}

fn print_report(r: &RunReport) {
    println!("device: {}", r.device_name);
    println!(
        "title range: {:#x} + {:#x}; {} (process address {:#x})",
        r.address.title_base,
        r.address.span,
        if r.address.exact { "exact addresses reserved" } else { "exact addresses taken: using an offset" },
        r.address.host_base
    );
    println!("setup {:.1} ms wall (device, pool, renderer)", ms(r.setup_ns));
    for f in &r.frames {
        print_frame(f);
    }
    print_extra(r);
    let m = &r.memory;
    println!(
        "memory: {} records, {} pages mapped, {} slots unmapped, {} page entries applied ({} bytes), {} for unknown pages, {} frees refused",
        m.records, m.pages_mapped, m.slots_unmapped, m.entries_applied, m.bytes_written, m.entries_for_unknown_pages, m.frees_refused
    );
    println!(
        "builds: {} shaders, {} pipelines; worker cpu in all {:.1} ms; queue records not executed (signal, wait, mapping notes): {}",
        r.builds.0, r.builds.1, ms(r.worker_cpu_total_ns), r.queue_records_ignored
    );
    for reason in &r.drop_reasons {
        println!("dropped because: {reason}");
    }
    for f in &r.failures {
        println!("failed: {f}");
    }
    println!("total wall {:.2} s", r.wall_s);
}

fn pct(v: &mut [u64], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[(((v.len() - 1) as f64) * p).round() as usize]
}

fn print_extra(r: &RunReport) {
    println!("memory available (MemAvailable KiB) at stages:");
    for (what, kib) in &r.mem {
        println!("  {what:<44} {:>10} KiB ({:.2} GiB)", kib, *kib as f64 / (1u64 << 20) as f64);
    }
    println!(
        "pool and mirror made in {:.1} ms; memory records before the snapshot {:.1} ms wall; snapshot planning pass {:.1} ms; snapshot application and later memory work {:.1} ms",
        ms(r.world_ns),
        ms(r.memory_phases_ns[0]),
        ms(r.memory_phases_ns[1]),
        ms(r.memory_phases_ns[2])
    );
    let m = &r.memory;
    println!(
        "pages: {} ids allocated by the trace; {} slots shown, {} of them mapped in this process (a pool page behind them); pool pages S {} V {}; ids that got a pool page from page data {}, from GPU writes {}, from CPU writes {}",
        m.ids_allocated, r.shown.0, r.shown.1, m.real_pages[0], m.real_pages[1], m.ids_real_from_data, m.ids_real_from_writes, m.ids_real_from_cpu
    );
    println!(
        "pages named by ranges the GPU reads or writes (distinct): {} with a pool page, {} data-less (read as zero), {} not mapped at all; map/unmap {:.1} ms, pool page allocation {:.1} ms",
        m.gpu_named_real, m.gpu_named_virtual, m.gpu_named_unmapped, ms(m.map_ns), ms(m.alloc_ns)
    );
    println!(
        "sparse mirror: {} pages bound lazily ({} page checks found them already bound)",
        r.mirror.ensured_pages, r.mirror.already_bound
    );
    println!("submissions (gpu clock stamps: start, end after a barrier; title = first draw stamp to end; fence wall = vkQueueSubmit returned to fence signalled; replay-thread cpu; lazy binds and flush wall):");
    let t0 = r.submissions.iter().filter(|s| s.total_valid).map(|s| s.start_ns).min().unwrap_or(0);
    for (i, s) in r.submissions.iter().enumerate() {
        println!(
            "  {:>2}: {:>2} recordings {:>6} records {:>5} draws+dispatches ({} issued)  starts +{} ms  gpu total {} ms  title {} ms  fence wall {:>8.3} ms  cpu {:>8.2} ms  binds {:>5} in {:.2} ms",
            i + 1,
            s.recordings,
            s.records,
            s.draws,
            s.issued,
            if s.total_valid { format!("{:>9.3}", ms(s.start_ns - t0)) } else { "      n/a".to_string() },
            if s.total_valid { format!("{:>8.3}", ms(s.gpu_total_ns)) } else { "     n/a".to_string() },
            if s.abs_valid { format!("{:>8.3}", ms(s.gpu_title_ns)) } else { "     n/a".to_string() },
            ms(s.wait_ns),
            ms(s.cpu_ns),
            s.binds,
            ms(s.bind_ns)
        );
    }
    println!(
        "  summed over submissions: gpu total {:.3} ms ({} timed), title {:.3} ms, fence wall {:.3} ms; replay-thread cpu per list call over all submissions: {:.3} us",
        ms(r.submissions.iter().filter(|s| s.total_valid).map(|s| s.gpu_total_ns).sum()),
        r.submissions.iter().filter(|s| s.total_valid).count(),
        ms(r.submissions.iter().filter(|s| s.abs_valid).map(|s| s.gpu_title_ns).sum()),
        ms(r.submissions.iter().map(|s| s.wait_ns).sum()),
        r.submissions.iter().map(|s| s.cpu_ns).sum::<u64>() as f64 / 1000.0 / r.submissions.iter().map(|s| s.records).sum::<u64>().max(1) as f64
    );
    if r.submissions.iter().any(|s| s.skipped) {
        println!("  submissions whose GPU work was left out (TESSERA_SKIP_SUBMISSION): {:?}", r.submissions.iter().enumerate().filter(|(_, s)| s.skipped).map(|(i, _)| i + 1).collect::<Vec<_>>());
    }
    if r.submissions.iter().any(|s| s.chain_k > 0) {
        println!("repeats (TESSERA_REPEAT_FRAME): per submission, the first run (gpu total above), k single runs (ms), and k runs chained in one queue submission (ms per run; clamp records emptied for the budget in the chain):");
        let (mut cold, mut warm, mut chain) = (0u64, 0u64, 0u64);
        for (i, s) in r.submissions.iter().enumerate().filter(|(_, s)| s.chain_k > 0) {
            let runs: Vec<String> = s.repeat_ns.iter().map(|n| format!("{:.3}", ms(*n))).collect();
            let best = s.repeat_ns.iter().copied().filter(|n| *n > 0).min().unwrap_or(0);
            println!("  {:>2}: first {:>8.3}  single runs [{}]  chained {:>8.3} per run ({} runs, {} emptied)", i + 1, ms(s.gpu_total_ns), runs.join(" "), ms(s.chain_ns / u64::from(s.chain_k.max(1))), s.chain_k, s.chain_budget_emptied);
            cold += s.gpu_total_ns;
            warm += best;
            chain += s.chain_ns / u64::from(s.chain_k.max(1));
        }
        println!("  over the repeated submissions: first {:.3} ms, best single run {:.3} ms, chained per run {:.3} ms", ms(cold), ms(warm), ms(chain));
    }
    tessera_render::breakdown::print(&r.submissions);
    let tt = &r.textures;
    println!("textures: {} upload batches, {:.1} ms wall on the queue; by format (asked, converted [complete/partial], bytes in, bytes out, cpu ms, not converted):", tt.batches, ms(tt.upload_wall_ns));
    let mut tot = (0u64, 0u64, 0u64, 0u64, 0u64);
    for (f, s) in &tt.by_format {
        println!(
            "  format {f:>3}: asked {:>6} converted {:>6} [{}/{}] in {:>12} out {:>12} cpu {:>8.1} ms{}",
            s.asked,
            s.converted,
            s.complete,
            s.partial,
            s.bytes_in,
            s.bytes_out,
            ms(s.ns),
            if s.skipped.is_empty() { String::new() } else { format!("  not converted: {:?}", s.skipped) }
        );
        tot = (tot.0 + s.asked, tot.1 + s.converted, tot.2 + s.bytes_in, tot.3 + s.bytes_out, tot.4 + s.ns);
    }
    println!("  all: asked {} converted {} bytes in {} out {} cpu {:.1} ms", tot.0, tot.1, tot.2, tot.3, ms(tot.4));
    println!("images made {} ({} bytes of driver memory); image failures by reason: {:?}", r.images.0, r.images.1, r.object_failures);
    let mut t: Vec<u64> = r.pipeline_timings.iter().map(|t| t.total_ns).collect();
    println!(
        "pipelines: {} defined, {} built ({} failed); build cpu per pipeline mean {:.2} ms p95 {:.2} ms max {:.2} ms; failures {:?}; interface findings {:?}",
        r.pipelines_defined,
        r.pipeline_timings.len(),
        r.pipeline_timings.iter().filter(|t| !t.ok).count(),
        ms(t.iter().sum::<u64>() / t.len().max(1) as u64),
        ms(pct(&mut t, 0.95)),
        ms(t.iter().copied().max().unwrap_or(0)),
        r.pipeline_failures,
        r.pipeline_warnings
    );
    println!("targets drawn to: {}", r.targets_drawn);
    for t in &r.targets_written {
        println!("  target file: {t}");
    }
    // Reasons and executed counts per opcode, summed over frames.
    let mut total = tessera_render::stats::Stats::default();
    let mut desc = tessera_render::stats::DescriptorStats::default();
    for f in &r.frames {
        total.add(&f.stats.get());
        desc.add(&f.descriptors);
    }
    println!("list records by opcode: count, executed, counted and not executed (reasons follow):");
    for (op, n) in total.by_opcode() {
        let ex = total.issued_of(op);
        println!("  {:<36} {:>7} executed {:>7} not executed {:>7}", op.name(), n, ex, n - ex.min(n));
    }
    println!("not executed, by opcode and reason:");
    let mut rows: Vec<_> = total.reasons.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1));
    for ((op, why), n) in rows {
        println!("  {n:>7} x {op}: {why}");
    }
    println!(
        "bytes named by draws: vertex views {}, index data {}, indirect commands the GPU may run {}",
        total.bytes_vertex, total.bytes_index, total.indirect_commands
    );
    println!("descriptor kinds written (constant, shader, unordered, sampler, console sampler, placed): {:?}; not written, by reason:", desc.kinds);
    for (why, n) in &desc.reasons {
        println!("  {n:>7} x {why}");
    }
}

fn check_scene(name: &str, r: &RunReport) -> Result<(), String> {
    let (_, expected) = tessera_render::scenes::scene(name).map_err(|e| e.to_string())?;
    let frames: Vec<&FrameReport> = r.frames.iter().filter(|f| f.index > 0).collect();
    if frames.len() != expected.len() {
        return Err(format!("the replay has {} frames, the scene {}", frames.len(), expected.len()));
    }
    let mut bad = 0;
    for (f, e) in frames.iter().zip(&expected) {
        let Some(img) = &f.image else { return Err(format!("frame {} has no image", f.index)) };
        let wrong = if img.width != e.width || img.height != e.height || img.pixels.len() != e.rgba.len() {
            usize::MAX
        } else {
            img.pixels.chunks(4).zip(e.rgba.chunks(4)).filter(|(a, b)| a != b).count()
        };
        println!("scene {name} frame {}: {}", f.index, if wrong == 0 { "image matches".to_string() } else { format!("{wrong} pixels differ") });
        if wrong != 0 {
            bad += 1;
        }
    }
    if bad == 0 { Ok(()) } else { Err(format!("{bad} frames differ from the scene's picture")) }
}

/// The folder for derived data: `--data-dir`, else `$TESSERA_DATA_DIR`.
fn data_dir(given: Option<PathBuf>) -> Result<PathBuf, String> {
    given.or_else(|| std::env::var_os("TESSERA_DATA_DIR").map(PathBuf::from)).ok_or_else(|| "set TESSERA_DATA_DIR or give --data-dir".to_string())
}

fn shaders_command(args: &[String]) -> Result<(), String> {
    let (mut trace, mut dir, mut threads, mut runs, mut validate, mut write_cache) = (None, None, 1usize, 1usize, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |n: &str| it.next().cloned().ok_or(format!("{n} needs a value"));
        match a.as_str() {
            "--threads" => threads = value("--threads")?.parse().map_err(|_| "--threads needs a number")?,
            "--runs" => runs = value("--runs")?.parse().map_err(|_| "--runs needs a number")?,
            "--data-dir" => dir = Some(PathBuf::from(value("--data-dir")?)),
            "--validate" => validate = true,
            "--write-cache" => write_cache = true,
            f if !f.starts_with('-') && trace.is_none() => trace = Some(resolve(f)),
            o => return Err(format!("unknown argument {o:?}")),
        }
    }
    shader_tool::run(&shader_tool::ShaderOptions { trace: trace.ok_or("a trace file is needed")?, data_dir: data_dir(dir)?, threads, runs, validate, write_cache })
}

fn pipelines_command(args: &[String]) -> Result<(), String> {
    let (mut trace, mut dir, mut threads, mut count, mut batch) = (None, None, 8usize, 2000usize, 2000usize);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |n: &str| it.next().cloned().ok_or(format!("{n} needs a value"));
        match a.as_str() {
            "--threads" => threads = value("--threads")?.parse().map_err(|_| "--threads needs a number")?,
            "--count" => count = value("--count")?.parse().map_err(|_| "--count needs a number (0 for all)")?,
            "--batch" => batch = value("--batch")?.parse().map_err(|_| "--batch needs a number")?,
            "--data-dir" => dir = Some(PathBuf::from(value("--data-dir")?)),
            f if !f.starts_with('-') && trace.is_none() => trace = Some(resolve(f)),
            o => return Err(format!("unknown argument {o:?}")),
        }
    }
    pipeline_tool::run(&pipeline_tool::PipelineOptions { trace: trace.ok_or("a trace file is needed")?, data_dir: data_dir(dir)?, count, threads, batch })
}

/// Before the device is made: the dry check of the requested frames. False (refuse to start) when a finding that can hang
/// the card is present, unless `TESSERA_FORCE=1`. `TESSERA_PREFLIGHT=0` skips the check (the dry walk of frame 1 takes about a minute).
fn preflight(a: &Args) -> bool {
    if std::env::var("TESSERA_PREFLIGHT").is_ok_and(|v| v == "0") {
        eprintln!("tessera-replay: preflight skipped (TESSERA_PREFLIGHT=0)");
        return true;
    }
    let frames = a.opts.max_frames.map(|n| u64::from(n) + 1);
    eprintln!("tessera-replay: preflight: dry check of the requested frames (no device yet)");
    let report = match tessera_render::dry::run_frames(&a.trace, frames) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("tessera-replay: preflight failed: {e}");
            return std::env::var("TESSERA_FORCE").is_ok_and(|v| v == "1");
        }
    };
    let hang = tessera_render::dry::hang_findings(&report);
    if hang.is_empty() {
        eprintln!("tessera-replay: preflight: no finding that can hang the card ({} finding kinds, all picture-only)", report.counts.len());
        return true;
    }
    eprintln!("tessera-replay: preflight found {} kind(s) of finding that can hang the card:", hang.len());
    for (k, n, why) in &hang {
        eprintln!("  {n:>8}  {k}\n            why: {why}");
    }
    if std::env::var("TESSERA_FORCE").is_ok_and(|v| v == "1") {
        eprintln!("tessera-replay: TESSERA_FORCE=1: starting anyway");
        return true;
    }
    eprintln!("tessera-replay: refusing to start (exit code 3). TESSERA_FORCE=1 starts anyway; TESSERA_DRY=1 prints the full check.");
    false
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("pipelines") {
        return match pipelines_command(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("tessera-replay pipelines: {e}");
                ExitCode::from(1)
            }
        };
    }
    if args.first().map(String::as_str) == Some("shaders") {
        return match shaders_command(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("tessera-replay shaders: {e}");
                ExitCode::from(1)
            }
        };
    }
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let a = match parse(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("tessera-replay: {e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    if std::env::var_os("TESSERA_DRY").is_some_and(|v| v != "0") {
        // CPU only: no Vulkan device is made on this path.
        return match tessera_render::dry::run(&a.trace) {
            Ok(r) => {
                for l in &r.lines {
                    println!("{l}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("tessera-replay (dry): {}: {e}", a.trace.display());
                ExitCode::from(1)
            }
        };
    }
    if !preflight(&a) {
        return ExitCode::from(3);
    }
    let report = match Replayer::run(&a.trace, &a.opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("tessera-replay: {}: {e}", a.trace.display());
            return ExitCode::from(1);
        }
    };
    print_report(&report);
    if let Some(dir) = &a.image_dir {
        for f in &report.frames {
            if let Some(img) = &f.image {
                match write_image(dir, &format!("frame-{:03}", f.index), img) {
                    Ok(p) => println!("wrote {}", p.display()),
                    Err(e) => eprintln!("tessera-replay: {}: {e}", dir.display()),
                }
            }
        }
    }
    if let Some(name) = &a.check_scene
        && let Err(e) = check_scene(name, &report)
    {
        eprintln!("tessera-replay: {e}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
