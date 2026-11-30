//! `tessera-replay pipelines <trace>`: builds Vulkan pipelines from the trace's pipeline definitions with
//! the shaders converted by `tessera-replay shaders` (read from the shader cache), and reports how many
//! were created, why the others failed, and what a build costs. This checks the decoding of the
//! pipeline state (blend, rasteriser, depth-stencil, render target formats, topology, sample count,
//! input layout) and the vertex-to-pixel interface of real pairs against what the driver accepts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tessera_proto::any::AnyCall;
use tessera_proto::object::ObjectId;
use tessera_proto::record::RecordReader;
use tessera_render::device::{RenderDevice, create_shared_gpu};
use tessera_render::pipelines::{PipelineDef, Pipelines};
use tessera_render::tracefile::TraceFile;

/// Options of the `pipelines` command.
pub struct PipelineOptions {
    /// The trace.
    pub trace: PathBuf,
    /// Folder of the shader cache (`<dir>/shaders`).
    pub data_dir: PathBuf,
    /// How many definitions to build; 0 for all.
    pub count: usize,
    /// Worker threads.
    pub threads: usize,
    /// Definitions per batch (pipelines of a batch are destroyed before the next).
    pub batch: usize,
}

fn stage_set(d: &PipelineDef) -> String {
    let mut v: Vec<u32> = d.shaders.iter().map(|s| s.stage).collect();
    v.sort_unstable();
    v.iter().map(|s| tessera_render::pipelines::stage_name(*s)).collect::<Vec<_>>().join("+")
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

/// Runs the command.
pub fn run(o: &PipelineOptions) -> Result<(), String> {
    let mut file = TraceFile::open(&o.trace).map_err(|e| e.to_string())?;
    let mut defs: Vec<PipelineDef> = Vec::new();
    for ti in file.timeline.clone() {
        let payload = file.read(ti).map_err(|e| e.to_string())?;
        let words = tessera_proto::reader::payload_words(&payload).ok_or("a timeline chunk is not whole words")?;
        for rec in RecordReader::new(&words).flatten() {
            if let Some(AnyCall::CreatePipeline(c)) = AnyCall::decode(rec.opcode, rec.args) {
                defs.push(PipelineDef::from_record(rec.object(), &c));
            }
        }
    }
    println!("pipeline definitions: {}", defs.len());
    // Distinct shader sets and pairs over every definition.
    let key = |d: &PipelineDef| {
        let mut h: Vec<[u8; 32]> = d.shaders.iter().map(|s| s.hash).collect();
        h.sort_unstable();
        h
    };
    let all_sets: BTreeSet<Vec<[u8; 32]>> = defs.iter().map(key).collect();
    type KindStats = (u64, BTreeSet<Vec<[u8; 32]>>);
    let mut by_kind: BTreeMap<String, KindStats> = BTreeMap::new();
    for d in &defs {
        let e = by_kind.entry(stage_set(d)).or_default();
        e.0 += 1;
        e.1.insert(key(d));
    }
    println!("distinct shader sets over all definitions: {} (a pipeline cache keyed by shader set alone would hold {} entries for {} pipelines)", all_sets.len(), all_sets.len(), defs.len());
    for (k, (n, s)) in &by_kind {
        println!("  {k:<8} {n:>7} definitions, {:>6} distinct shader sets", s.len());
    }
    // A sample that keeps the mix of stage sets: every k-th definition of each kind, in order.
    let want = if o.count == 0 || o.count >= defs.len() { defs.len() } else { o.count };
    let mut sample: Vec<usize> = Vec::new();
    if want == defs.len() {
        sample = (0..defs.len()).collect();
    } else {
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, d) in defs.iter().enumerate() {
            groups.entry(stage_set(d)).or_default().push(i);
        }
        for g in groups.values() {
            let take = ((g.len() as f64 / defs.len() as f64) * want as f64).round().max(1.0) as usize;
            let step = g.len() as f64 / take as f64;
            for k in 0..take.min(g.len()) {
                sample.push(g[((k as f64) * step) as usize]);
            }
        }
        sample.sort_unstable();
        sample.dedup();
    }
    println!("building {} definitions with {} worker threads, batches of {}", sample.len(), o.threads, o.batch);
    let gpu = create_shared_gpu().map_err(|e| e.to_string())?;
    let dev = Arc::new(RenderDevice::new(gpu));
    let cache_dir = o.data_dir.join("shaders");
    let pipes = Pipelines::new(dev, file.shaders.clone(), cache_dir, o.threads);
    let t_all = Instant::now();
    let mut created = 0u64;
    let mut failed: BTreeMap<String, u64> = BTreeMap::new();
    let mut failed_by_kind: BTreeMap<String, u64> = BTreeMap::new();
    let mut ok_by_kind: BTreeMap<String, u64> = BTreeMap::new();
    let mut built_sets: BTreeSet<Vec<[u8; 32]>> = BTreeSet::new();
    let mut ok_sets: BTreeSet<Vec<[u8; 32]>> = BTreeSet::new();
    let mut state_issues: BTreeMap<String, u64> = BTreeMap::new();
    let mut input_formats: BTreeMap<u32, u64> = BTreeMap::new();
    let mut sample_counts: BTreeMap<u32, u64> = BTreeMap::new();
    let mut rt_formats: BTreeMap<u32, u64> = BTreeMap::new();
    let mut topologies: BTreeMap<u32, u64> = BTreeMap::new();
    for chunk in sample.chunks(o.batch.max(1)) {
        for &i in chunk {
            let d = &defs[i];
            pipes.define(d.clone());
            pipes.need(d.id);
            built_sets.insert(key(d));
            for f in &d.state.input_formats {
                *input_formats.entry(*f).or_default() += 1;
            }
            *sample_counts.entry(d.state.sample_count).or_default() += 1;
            *topologies.entry(d.state.topology_type).or_default() += 1;
            for f in d.state.rt_formats.iter().take(d.state.num_rt as usize) {
                *rt_formats.entry(*f).or_default() += 1;
            }
            if d.state.dsv_format != 0 {
                *rt_formats.entry(1000 + d.state.dsv_format).or_default() += 1;
            }
            for s in &d.state.issues {
                *state_issues.entry(s.clone()).or_default() += 1;
            }
        }
        pipes.wait_all();
        for &i in chunk {
            let d = &defs[i];
            // A graphics pipeline exists per set of attachments: build the one with the formats the title's state declares.
            let mut colors = [ash::vk::Format::UNDEFINED; 8];
            for (i, c) in colors.iter_mut().enumerate().take(d.state.num_rt as usize) {
                *c = tessera_render::objects::vk_format(d.state.rt_formats[i]).unwrap_or(ash::vk::Format::UNDEFINED);
            }
            let depth = if d.state.dsv_format != 0 { tessera_render::objects::vk_format_for(d.state.dsv_format, true).unwrap_or(ash::vk::Format::UNDEFINED) } else { ash::vk::Format::UNDEFINED };
            let (r, _) = pipes.get_variant(d.id, tessera_render::pipelines::AttachKey { colors, depth });
            match r {
                Ok(Some(_)) => {
                    created += 1;
                    *ok_by_kind.entry(stage_set(d)).or_default() += 1;
                    ok_sets.insert(key(d));
                }
                Ok(None) => {
                    *failed.entry("never built".into()).or_default() += 1;
                }
                Err(m) => {
                    *failed_by_kind.entry(stage_set(d)).or_default() += 1;
                    *failed.entry(m.chars().take(160).collect()).or_default() += 1;
                }
            }
            pipes.forget(d.id);
        }
    }
    let wall = t_all.elapsed();
    let timings = pipes.timings();
    let mut total: Vec<u64> = timings.iter().map(|t| t.total_ns).collect();
    let mut shader: Vec<u64> = timings.iter().map(|t| t.shader_ns).collect();
    let mut create: Vec<u64> = timings.iter().map(|t| t.create_ns).collect();
    println!("created {created} of {} ({} failed); wall {:.2} s ({:.0} pipelines per second with {} threads)", sample.len(), sample.len() as u64 - created, wall.as_secs_f64(), sample.len() as f64 / wall.as_secs_f64(), o.threads);
    println!("by stage set, created / failed:");
    for k in by_kind.keys() {
        let (ok, bad) = (ok_by_kind.get(k).copied().unwrap_or(0), failed_by_kind.get(k).copied().unwrap_or(0));
        if ok + bad > 0 {
            println!("  {k:<8} {ok:>7} / {bad}");
        }
    }
    println!("failures by reason:");
    for (m, n) in &failed {
        println!("  {n:>7} x {m}");
    }
    println!(
        "worker cpu per pipeline: total mean {:.2} ms p95 {:.2} ms max {:.2} ms; shader lookup (cache read) mean {:.2} ms p95 {:.2} ms max {:.2} ms; Vulkan creation call mean {:.2} ms p95 {:.2} ms max {:.2} ms",
        ms(total.iter().sum::<u64>() / total.len().max(1) as u64),
        ms(pct(&mut total, 0.95)),
        ms(total.iter().copied().max().unwrap_or(0)),
        ms(shader.iter().sum::<u64>() / shader.len().max(1) as u64),
        ms(pct(&mut shader, 0.95)),
        ms(shader.iter().copied().max().unwrap_or(0)),
        ms(create.iter().sum::<u64>() / create.len().max(1) as u64),
        ms(pct(&mut create, 0.95)),
        ms(create.iter().copied().max().unwrap_or(0)),
    );
    println!("distinct shader sets in the sample {}; of them that gave a pipeline {}", built_sets.len(), ok_sets.len());
    println!("vertex or mesh to pixel interface findings (a pixel input with no matching output): {:?}", pipes.warnings());
    println!("state decoded from the sample: sample counts {sample_counts:?}; topology types {topologies:?}; unparsed-state issues {state_issues:?}");
    println!("render target formats by DXGI number (1000+n is a depth format): {rt_formats:?}");
    println!("input layout element formats: {input_formats:?}");
    let _ = ObjectId::NULL;
    Ok(())
}
