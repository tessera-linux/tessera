//! `tessera-replay shaders <trace>`: converts every shader container of a trace (console container to
//! DXIL by the vendored translator, DXIL to SPIR-V by dxil-spirv), validates the SPIR-V with
//! `spirv-val`, and reports counts, grouped failure messages and timings. Output files (SPIR-V) go to
//! `<data dir>/spv`, never into the repository.
//!
//! Needs the `dxil-spirv` feature; without it every container fails in the second step and the tool
//! says so.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tessera_render::tracefile::TraceFile;
use tessera_shaders::compiled::{UserDataWord, spirv_key};
use tessera_shaders::spirv::DxilToSpirv;
use tessera_shaders::{Compiled, ShaderCache};

/// Options of the `shaders` command.
pub struct ShaderOptions {
    /// The trace.
    pub trace: PathBuf,
    /// Output and cache folder.
    pub data_dir: PathBuf,
    /// Worker threads (1 is single threaded).
    pub threads: usize,
    /// Repeat the whole conversion this many times.
    pub runs: usize,
    /// Run spirv-val on every module of the first run.
    pub validate: bool,
    /// Store the converted shaders in the shader cache during the first run.
    pub write_cache: bool,
}

#[derive(Clone, Default)]
struct One {
    /// 0 ok, 1 translator failed, 2 dxil-spirv failed.
    outcome: u8,
    message: String,
    translate_ns: u64,
    convert_ns: u64,
    cpu_ns: u64,
    spirv: Option<Vec<u8>>,
    /// Heap accesses the index clamp would bound, and ones it could not rewrite.
    clamped: u32,
    unhandled: u32,
}

fn normalise(m: &str) -> String {
    let mut out = String::new();
    let mut prev_digit = false;
    for ch in m.chars() {
        if ch.is_ascii_digit() {
            if !prev_digit {
                out.push('#');
            }
            prev_digit = true;
        } else {
            prev_digit = false;
            out.push(ch);
        }
    }
    out.chars().take(240).collect()
}

fn stage_name(s: u32) -> &'static str {
    match s {
        1 => "VS",
        2 => "PS",
        3 => "DS",
        4 => "HS",
        5 => "GS",
        6 => "CS",
        23 => "AS",
        24 => "MS",
        _ => "?",
    }
}

fn backend() -> Box<dyn DxilToSpirv + Send + Sync> {
    #[cfg(feature = "dxil-spirv")]
    {
        Box::new(tessera_shaders::DxilSpirv)
    }
    #[cfg(not(feature = "dxil-spirv"))]
    {
        Box::new(tessera_shaders::spirv::Unlinked)
    }
}

fn convert_one(container: &[u8], be: &dyn DxilToSpirv, keep: bool, cache: Option<&ShaderCache>) -> One {
    let mut o = One::default();
    let c0 = tessera_render::stats::thread_cpu_ns();
    let t0 = Instant::now();
    // The translator and the converter may panic on input they were not written for; a panic is a failure
    // of that step with its message, not the end of the run.
    let tr = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tessera_shaders::translate(container)));
    o.translate_ns = t0.elapsed().as_nanos() as u64;
    let dxil = match tr {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => {
            o.outcome = 1;
            o.message = e.to_string();
            o.cpu_ns = tessera_render::stats::thread_cpu_ns() - c0;
            return o;
        }
        Err(p) => {
            o.outcome = 1;
            o.message = format!("panic: {}", panic_text(&p));
            o.cpu_ns = tessera_render::stats::thread_cpu_ns() - c0;
            return o;
        }
    };
    let t1 = Instant::now();
    let sp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| be.convert(&dxil)));
    o.convert_ns = t1.elapsed().as_nanos() as u64;
    o.cpu_ns = tessera_render::stats::thread_cpu_ns() - c0;
    match sp {
        Ok(Ok(s)) => {
            // Only counted (the clamp is not applied to the kept bytes): the limits are those of a 1,048,576-slot heap.
            let (_, r) = tessera_shaders::heap_clamp::clamp_heap_indices(&s.words, tessera_shaders::heap_clamp::Limits { resource: 1 << 20, sampler: 4095 });
            o.clamped = r.clamped;
            o.unhandled = r.unhandled;
            if keep {
                o.spirv = Some(s.bytes());
            }
            if let Some(cache) = cache {
                let sh = &dxil.shader;
                let compiled = Compiled {
                    spirv: s,
                    hw_stage: sh.stage,
                    user_data: sh.user_data.iter().map(|u| UserDataWord { index: u.index, slot: u.slot, root: u.root, dword: u.dword }).collect(),
                    samplers: sh.samplers.clone(),
                    root_cbvs: sh.root_cbvs.clone(),
                    root_srvs: sh.root_srvs.clone(),
                    root_uavs: sh.root_uavs.clone(),
                };
                let _ = cache.cache().put(&spirv_key(container, &be.name()), &compiled.to_bytes());
            }
        }
        Ok(Err(e)) => {
            o.outcome = 2;
            o.message = e.to_string();
        }
        Err(p) => {
            o.outcome = 2;
            o.message = format!("panic: {}", panic_text(&p));
        }
    }
    o
}

fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>().map(|s| (*s).to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "(no message)".into())
}

fn pct(v: &mut [u64], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[(((v.len() - 1) as f64) * p).round() as usize]
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// Runs the command; returns the process exit status.
pub fn run(o: &ShaderOptions) -> Result<(), String> {
    let mut file = TraceFile::open(&o.trace).map_err(|e| e.to_string())?;
    let _ = &mut file;
    let mut list: Vec<([u8; 32], u32)> = file.shader_stages.iter().map(|(h, s)| (*h, *s)).collect();
    list.sort();
    let store = file.shaders.clone();
    println!("containers: {} ({} bytes)", list.len(), list.iter().map(|(h, _)| store[h].len() as u64).sum::<u64>());
    let mut stage_count: BTreeMap<&str, u64> = BTreeMap::new();
    for (_, s) in &list {
        *stage_count.entry(stage_name(*s)).or_default() += 1;
    }
    println!("by stage: {stage_count:?}");
    // The translator is chatty about panics through the default hook; the messages are collected instead.
    std::panic::set_hook(Box::new(|_| {}));
    let be: Arc<dyn DxilToSpirv + Send + Sync> = Arc::from(backend());
    let cache = ShaderCache::new(o.data_dir.join("shaders"));
    let mut first_results: Vec<One> = Vec::new();
    for run in 0..o.runs.max(1) {
        let keep = run == 0;
        let next = Arc::new(AtomicUsize::new(0));
        let results: Arc<Mutex<Vec<One>>> = Arc::new(Mutex::new(vec![One::default(); list.len()]));
        let t = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..o.threads.max(1) {
                let (next, results, list, store, be, cache) = (next.clone(), results.clone(), &list, &store, be.clone(), &cache);
                let write_cache = run == 0 && o.write_cache;
                s.spawn(move || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= list.len() {
                            break;
                        }
                        let bytes = &store[&list[i].0];
                        let one = convert_one(bytes, be.as_ref(), keep, write_cache.then_some(cache));
                        results.lock().unwrap_or_else(|p| p.into_inner())[i] = one;
                    }
                });
            }
        });
        let wall = t.elapsed();
        let res = Arc::try_unwrap(results).map_err(|_| "results still shared")?.into_inner().unwrap_or_else(|p| p.into_inner());
        let ok = res.iter().filter(|r| r.outcome == 0).count();
        let mut per: Vec<u64> = res.iter().map(|r| r.translate_ns + r.convert_ns).collect();
        let mut cpu: Vec<u64> = res.iter().map(|r| r.cpu_ns).collect();
        let sum_cpu: u64 = cpu.iter().sum();
        let sum_tr: u64 = res.iter().map(|r| r.translate_ns).sum();
        let sum_cv: u64 = res.iter().map(|r| r.convert_ns).sum();
        println!(
            "run {} ({} threads): wall {:.2} s; {} converted of {}; cpu sum {:.2} s (translator wall sum {:.2} s, dxil-spirv wall sum {:.2} s); per shader wall (translate + convert) mean {:.2} ms p95 {:.2} ms max {:.2} ms; per shader cpu mean {:.2} ms p95 {:.2} ms max {:.2} ms",
            run + 1,
            o.threads.max(1),
            wall.as_secs_f64(),
            ok,
            res.len(),
            sum_cpu as f64 / 1e9,
            sum_tr as f64 / 1e9,
            sum_cv as f64 / 1e9,
            ms(per.iter().sum::<u64>() / per.len().max(1) as u64),
            ms(pct(&mut per, 0.95)),
            ms(*per.iter().max().unwrap_or(&0)),
            ms(sum_cpu / cpu.len().max(1) as u64),
            ms(pct(&mut cpu, 0.95)),
            ms(*cpu.iter().max().unwrap_or(&0)),
        );
        println!(
            "heap index clamp: {} of {} converted shaders have at least one clamped access ({} sites); {} shaders have an access it could not rewrite ({} sites)",
            res.iter().filter(|r| r.outcome == 0 && r.clamped > 0).count(),
            ok,
            res.iter().map(|r| u64::from(r.clamped)).sum::<u64>(),
            res.iter().filter(|r| r.unhandled > 0).count(),
            res.iter().map(|r| u64::from(r.unhandled)).sum::<u64>(),
        );
        if run == 0 {
            first_results = res;
        }
    }
    // Failures by step, grouped, and by stage.
    let mut by_stage: BTreeMap<(&str, u8), u64> = BTreeMap::new();
    let mut groups: [BTreeMap<String, u64>; 3] = Default::default();
    let mut raw: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (i, r) in first_results.iter().enumerate() {
        if r.outcome > 0 {
            let e = raw.entry(normalise(&r.message)).or_default();
            if e.len() < 6 && !e.contains(&r.message) {
                e.push(r.message.clone());
            }
        }
        *by_stage.entry((stage_name(list[i].1), r.outcome)).or_default() += 1;
        if r.outcome > 0 {
            *groups[r.outcome as usize].entry(normalise(&r.message)).or_default() += 1;
        }
    }
    println!("outcome by stage (0 converted, 1 translator failed, 2 dxil-spirv failed):");
    for ((s, out), n) in &by_stage {
        println!("  {s:<3} outcome {out}: {n}");
    }
    for (k, name) in [(1usize, "translator"), (2, "dxil-spirv")] {
        let total: u64 = groups[k].values().sum();
        println!("failed in the {name}: {total}");
        let mut rows: Vec<_> = groups[k].iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1));
        for (m, n) in rows.iter().take(25) {
            println!("  {n:>6} x {m}");
            for r in raw.get(*m).into_iter().flatten() {
                println!("           e.g. {}", r.chars().take(200).collect::<String>());
            }
        }
    }
    if o.validate {
        validate(o, &list, &first_results)?;
    }
    Ok(())
}

fn validate(o: &ShaderOptions, list: &[([u8; 32], u32)], res: &[One]) -> Result<(), String> {
    let dir = o.data_dir.join("spv");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut jobs: Vec<(usize, PathBuf)> = Vec::new();
    for (i, r) in res.iter().enumerate() {
        if let Some(b) = &r.spirv {
            let hex: String = list[i].0.iter().take(8).map(|b| format!("{b:02x}")).collect();
            let p = dir.join(format!("{hex}-{}.spv", stage_name(list[i].1)));
            std::fs::write(&p, b).map_err(|e| e.to_string())?;
            jobs.push((i, p));
        }
    }
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<(usize, bool, String)>> = Mutex::new(Vec::new());
    let t = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..o.threads.max(4) {
            s.spawn(|| {
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some((i, p)) = jobs.get(k) else { break };
                    let r = std::process::Command::new("/usr/bin/spirv-val").args(["--target-env", "vulkan1.3", "--scalar-block-layout"]).arg(p).output();
                    let (ok, msg) = match r {
                        Ok(r) if r.status.success() => (true, String::new()),
                        Ok(r) => (false, String::from_utf8_lossy(&r.stderr).lines().next().unwrap_or("").to_string()),
                        Err(e) => (false, format!("could not run spirv-val: {e}")),
                    };
                    out.lock().unwrap_or_else(|p| p.into_inner()).push((*i, ok, msg));
                }
            });
        }
    });
    let out = out.into_inner().unwrap_or_else(|p| p.into_inner());
    let bad: Vec<_> = out.iter().filter(|r| !r.1).collect();
    println!("spirv-val (--target-env vulkan1.3 --scalar-block-layout): {} modules, {} failed, {:.1} s wall", out.len(), bad.len(), t.elapsed().as_secs_f64());
    let mut groups: BTreeMap<String, u64> = BTreeMap::new();
    let mut stages: BTreeMap<&str, u64> = BTreeMap::new();
    for (i, _, m) in &bad {
        *groups.entry(normalise(m)).or_default() += 1;
        *stages.entry(stage_name(list[*i].1)).or_default() += 1;
    }
    println!("  failed by stage: {stages:?}");
    let mut rows: Vec<_> = groups.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1));
    for (m, n) in rows.iter().take(20) {
        println!("  {n:>6} x {m}");
    }
    let _ = std::io::stdout().flush();
    let _ = Path::new("");
    Ok(())
}
