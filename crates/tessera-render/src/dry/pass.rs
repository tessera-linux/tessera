//! Pass-level dump of the draws into chosen targets (`TESSERA_DRY_PASS=0x130c,0x11a8`, `docs/research/26-black-final-image.md`).
//!
//! CPU only. For every direct or indirect draw of frame 1 whose render or depth target is one of the named resources, the
//! dump prints the state the replay would give Vulkan: targets and formats, viewport, scissor, blend per target and write
//! mask, depth and stencil, cull and fill, topology, counts, index and vertex buffer ranges (whether their bytes are in the
//! trace, the first indices and the first vertices read as floats), non-zero root constants and views, the shader hashes and
//! every edge the flow graph has for the node. The bytes of the buffers come from `dry_mem::Mem`, which keeps page bytes only
//! for the ranges a pre-scan names (`pass_ranges`).
//!
//! // shortcut: vertex bytes are shown as raw floats. The console's vertex programs fetch their own data through buffer
//! descriptors, so the vertex buffer views of the list may not be what the shader reads; a view that is bound and empty is
//! reported, a shader that ignores it is not detected.

use super::{Dry, Ls};
use crate::dry_mem::RangeClass;
use crate::tracefile::TraceFile;
use crate::RenderError;
use std::collections::HashSet;
use tessera_proto::any::AnyCall;
use tessera_proto::{PAGE_SIZE, RecordReader};

/// Pass dump state: the chosen targets and the blocks printed at the end.
#[derive(Default)]
pub(super) struct Pass {
    pub targets: HashSet<u32>,
    pub blocks: Vec<(Option<u32>, String)>,
    /// Frame 1 draws by whether the pipeline declares an input layout: (without, with).
    pub layout_draws: (u64, u64),
    /// Distinct pipelines of those draws with a layout, and the formats their elements use.
    pub layout_pipelines: HashSet<u64>,
}

impl Pass {
    pub fn new() -> Pass {
        Pass { targets: pass_targets(), blocks: Vec::new(), layout_draws: (0, 0), layout_pipelines: HashSet::new() }
    }
}

/// The resource indices of `TESSERA_DRY_PASS` (hex, comma separated).
pub(super) fn pass_targets() -> HashSet<u32> {
    std::env::var("TESSERA_DRY_PASS").ok().map(|v| v.split(',').filter_map(|t| u32::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok()).collect()).unwrap_or_default()
}

/// Per-recording state of the pre-scan.
#[derive(Default)]
struct Scan {
    hit: bool,
    ib: Option<(u64, u32)>,
    vbs: Vec<(u64, u32)>,
    views: [u64; 32],
}

/// Ranges whose page bytes the pass dump needs: index and vertex buffer views and root views of the draws into the chosen targets.
pub(super) fn pass_ranges(file: &mut TraceFile, timeline: &[usize], targets: &HashSet<u32>) -> Result<Vec<(u64, u64)>, RenderError> {
    let mut pages = std::collections::BTreeSet::new();
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let mut add = |a: u64, len: u64| {
        if a == 0 {
            return;
        }
        let len = len.clamp(1, 16 << 20);
        for p in a / PAGE_SIZE..=(a + len - 1) / PAGE_SIZE {
            pages.insert(p);
        }
    };
    'all: for &ti in timeline {
        let payload = file.read(ti)?;
        let words = tessera_proto::reader::payload_words(&payload).ok_or_else(|| RenderError::Trace("a timeline chunk is not a whole number of words".into()))?;
        for rec in RecordReader::new(&words).flatten() {
            match AnyCall::decode(rec.opcode, rec.args) {
                Some(AnyCall::Execute(e)) => {
                    let ids: Vec<u32> = e.recordings.iter().collect();
                    for r in ids {
                        let words = file.recording_words(r)?;
                        let mut s = Scan::default();
                        for rec in RecordReader::new(&words).flatten() {
                            match AnyCall::decode(rec.opcode, rec.args) {
                                Some(AnyCall::OMSetRenderTargets(o)) => s.hit = o.views.iter().any(|v| targets.contains(&v.resource.index())),
                                Some(AnyCall::IASetIndexBuffer(i)) => s.ib = (i.present != 0).then_some((i.address, i.size)),
                                Some(AnyCall::IASetVertexBuffers(v)) => {
                                    s.vbs.clear();
                                    s.vbs.extend((0..(v.count as usize).min(32)).map(|i| (v.views[i].address, v.views[i].size)));
                                }
                                Some(AnyCall::SetGraphicsRootConstantBufferView(v)) if (v.slot as usize) < 32 => s.views[v.slot as usize] = v.address,
                                Some(AnyCall::SetGraphicsRootShaderResourceView(v)) if (v.slot as usize) < 32 => s.views[v.slot as usize] = v.address,
                                Some(AnyCall::DrawInstanced(_) | AnyCall::DrawIndexedInstanced(_)) if s.hit => {
                                    if let Some((a, n)) = s.ib {
                                        add(a, u64::from(n));
                                    }
                                    for &(a, n) in &s.vbs {
                                        add(a, u64::from(n));
                                    }
                                    for &a in s.views.iter().filter(|&&a| a != 0) {
                                        add(a, 2 * PAGE_SIZE);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Some(AnyCall::Present(_)) => break 'all,
                _ => {}
            }
        }
    }
    let mut out: Vec<(u64, u64)> = Vec::new();
    for p in pages {
        match out.last_mut() {
            Some(l) if l.1 == p * PAGE_SIZE => l.1 += PAGE_SIZE,
            _ => out.push((p * PAGE_SIZE, (p + 1) * PAGE_SIZE)),
        }
    }
    Ok(out)
}

fn f32s(b: &[u8]) -> String {
    b.as_chunks::<4>().0.iter().map(|c| format!("{:.4}", f32::from_le_bytes(*c))).collect::<Vec<_>>().join(" ")
}

impl Dry {
    /// The bytes of `[a, a+len)` when every part has them.
    fn pass_bytes(&self, a: u64, len: u64) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(len as usize);
        let mut ok = true;
        self.mem.for_each_part(a, len, |_, _, b| match b {
            Some(b) => out.extend_from_slice(b),
            None => ok = false,
        });
        ok.then_some(out)
    }

    /// Notes one draw into a chosen target. `nid` is the number of flow nodes before the draw was counted.
    pub(super) fn pass_note(&mut self, ls: &Ls, call: &AnyCall<'_>, here: &str, nid: usize) {
        if self.frame != 0 {
            return;
        }
        if let Some(def) = self.pipelines.get(&ls.pipeline) {
            if def.state.input_elements.is_empty() {
                self.pass.layout_draws.0 += 1;
            } else {
                self.pass.layout_draws.1 += 1;
                self.pass.layout_pipelines.insert(ls.pipeline.index().into());
            }
        }
        if self.pass.targets.is_empty() {
            return;
        }
        let hit = ls.rts.iter().flatten().chain(ls.dsv.iter()).any(|t| self.pass.targets.contains(&t.res.index()));
        if !hit {
            return;
        }
        let node = (self.flow.nodes.len() > nid).then_some(nid as u32);
        let mut s = String::new();
        let mut flags: Vec<String> = Vec::new();
        s += &format!("-- {here}\n");
        let (counts, indexed) = match call {
            AnyCall::DrawInstanced(d) => (format!("vertices {} instances {} start_vertex {} start_instance {}", d.vertex_count_per_instance, d.instance_count, d.start_vertex, d.start_instance), false),
            AnyCall::DrawIndexedInstanced(d) => (format!("indices {} instances {} start_index {} base_vertex {} start_instance {}", d.index_count_per_instance, d.instance_count, d.start_index, d.base_vertex, d.start_instance), true),
            AnyCall::ExecuteIndirect(e) => (format!("indirect: signature {:?} max_count {} args {:?}+{:#x} count {:?}", e.signature, e.max_count, e.arguments, e.arg_offset, e.count), false),
            _ => (String::new(), false),
        };
        let zero = match call {
            AnyCall::DrawInstanced(d) => d.vertex_count_per_instance == 0 || d.instance_count == 0,
            AnyCall::DrawIndexedInstanced(d) => d.index_count_per_instance == 0 || d.instance_count == 0,
            _ => false,
        };
        if zero {
            flags.push("ZERO COUNT: nothing is drawn".into());
        }
        s += &format!("   node {} {}\n", node.map_or("-".to_string(), |n| n.to_string()), counts);
        let tg = |t: &super::Rt| format!("{:#x} {} {}x{} samples {}", t.res.index(), crate::objects::format_label(t.vk), t.w, t.h, t.samples);
        for (i, t) in ls.rts.iter().enumerate() {
            if let Some(t) = t {
                s += &format!("   rt{i}: {}\n", tg(t));
            }
        }
        match &ls.dsv {
            Some(t) => s += &format!("   depth: {}\n", tg(t)),
            None => s += "   depth: none\n",
        }
        let sizes: Vec<(u64, u64)> = ls.rts.iter().flatten().chain(ls.dsv.iter()).map(|t| (t.w, t.h)).collect();
        let (tw, th) = sizes.iter().fold((u64::MAX, u64::MAX), |a, s| (a.0.min(s.0), a.1.min(s.1)));
        match ls.viewport {
            Some(v) => {
                s += &format!("   viewport: x {} y {} w {} h {} z {}..{}\n", v.x, v.y, v.width, v.height, v.min_depth, v.max_depth);
                if v.width <= 0.0 || v.height == 0.0 {
                    flags.push("EMPTY VIEWPORT".into());
                }
                if f64::from(v.x) >= tw as f64 || f64::from(v.y) >= th as f64 || f64::from(v.x + v.width) <= 0.0 || f64::from(v.y + v.height) <= 0.0 {
                    flags.push("VIEWPORT OUTSIDE THE TARGET".into());
                }
                if v.min_depth == v.max_depth {
                    flags.push(format!("viewport depth range is a point ({})", v.min_depth));
                }
            }
            None => s += "   viewport: none set (the replay uses the full target)\n",
        }
        match ls.scissor {
            Some(r) => {
                s += &format!("   scissor: {},{} .. {},{}\n", r.left, r.top, r.right, r.bottom);
                if r.right <= r.left || r.bottom <= r.top {
                    flags.push("EMPTY SCISSOR".into());
                }
                if i64::from(r.left) >= tw as i64 || i64::from(r.top) >= th as i64 || r.right <= 0 || r.bottom <= 0 {
                    flags.push("SCISSOR OUTSIDE THE TARGET".into());
                }
            }
            None => s += "   scissor: none set (the replay uses the full target)\n",
        }
        let Some(def) = self.pipelines.get(&ls.pipeline).cloned() else {
            s += "   pipeline never created\n";
            self.pass.blocks.push((node, s));
            return;
        };
        let st = &def.state;
        s += &format!("   pipeline {:#x} kind {} topology type {} list topology {} sample_count {} num_rt {}\n", ls.pipeline.index(), def.kind, st.topology_type, ls.topology, st.sample_count, st.num_rt);
        for sh in &def.shaders {
            let err = self.info.get(&sh.hash).and_then(|i| i.err.clone());
            s += &format!("   shader stage {} {:02x}{:02x}{:02x}{:02x}{}\n", sh.stage, sh.hash[0], sh.hash[1], sh.hash[2], sh.hash[3], err.map_or(String::new(), |e| format!(" TRANSLATION ERROR {e}")));
        }
        let mut all_masked = true;
        for i in 0..(st.num_rt.min(8) as usize) {
            let b = &st.blend[if st.independent_blend { i } else { 0 }];
            if b.mask != 0 {
                all_masked = false;
            }
            s += &format!("   blend rt{i}: enable {} colour src {} dst {} op {} alpha src {} dst {} op {} write mask {:#x} (pipeline format {})\n", b.enable, b.src, b.dst, b.op, b.src_a, b.dst_a, b.op_a, b.mask, st.rt_formats[i]);
            if b.enable && b.src == 1 && b.dst == 2 && b.src_a == 1 && b.dst_a == 2 {
                flags.push(format!("rt{i}: blend is ZERO*src + ONE*dst (keeps the destination)"));
            }
        }
        if st.num_rt > 0 && all_masked {
            flags.push("COLOUR WRITE MASK 0 ON EVERY TARGET".into());
        }
        if st.num_rt as usize != ls.rt_count as usize {
            flags.push(format!("pipeline has {} colour targets, list binds {}", st.num_rt, ls.rt_count));
        }
        s += &format!("   depth: enable {} write {} func {} bounds {} clip {} format {}; stencil enable {} read {:#x} write {:#x} front {:?} back {:?} ref {}\n", st.depth_enable, st.depth_write, st.depth_func, st.depth_bounds, st.depth_clip, st.dsv_format, st.stencil_enable, st.stencil_read, st.stencil_write, st.stencil_front, st.stencil_back, ls.stencil_ref);
        if st.depth_enable && st.depth_func == 1 {
            flags.push("DEPTH FUNC NEVER".into());
        }
        if let (Some(v), true) = (ls.viewport, st.depth_enable)
            && v.min_depth == 0.0
            && v.max_depth == 0.0
        {
            flags.push("depth test on with viewport depth 0..0".into());
        }
        s += &format!("   raster: fill {} cull {} front_ccw {} bias {} clamp {} slope {} alpha_to_coverage {}\n", st.fill_mode, st.cull_mode, st.front_ccw, st.depth_bias, st.depth_bias_clamp, st.slope_bias, st.alpha_to_coverage);
        if let Some(f) = ls.blend_factor {
            s += &format!("   blend factor {f:?}\n");
        }
        if let Some(b) = ls.depth_bounds {
            s += &format!("   depth bounds {b:?}\n");
        }
        for i in &st.issues {
            s += &format!("   pipeline state issue: {i}\n");
        }
        // Input layout: what the title declared for the vertex stage's stage inputs, and what the replay gives Vulkan.
        if st.input_elements.is_empty() {
            s += "   input layout: none declared\n";
        } else {
            let els: Vec<String> = st.input_elements.iter().map(|(n, i, f, sl, o, c)| format!("{n}{i} fmt {f} slot {sl} off {} {}", if *o == u32::MAX { "append".to_string() } else { o.to_string() }, if *c == 0 { "vertex" } else { "instance" })).collect();
            s += &format!("   input layout ({} elements, the replay builds an EMPTY Vulkan vertex input state, pipelines.rs `let vi`): {}\n", els.len(), els.join("; "));
        }
        // Index buffer.
        match ls.ib {
            Some((a, size, fmt)) => {
                let class = self.mem.range(a, u64::from(size).max(1));
                s += &format!("   index buffer @{a:#x} size {size} format {fmt}: {}\n", class.label());
                if let (AnyCall::DrawIndexedInstanced(d), Some(_)) = (call, ls.index_view) {
                    let w: u64 = if fmt == 42 { 4 } else { 2 };
                    let n = u64::from(d.index_count_per_instance).min(4096);
                    let off = u64::from(d.start_index) * w;
                    if off + u64::from(d.index_count_per_instance) * w > u64::from(size) {
                        flags.push("INDEX RANGE RUNS PAST THE INDEX BUFFER VIEW".into());
                    }
                    match self.pass_bytes(a + off, n * w) {
                        Some(b) => {
                            let idx: Vec<u32> = b.chunks_exact(w as usize).map(|c| if w == 4 { u32::from_le_bytes([c[0], c[1], c[2], c[3]]) } else { u32::from(u16::from_le_bytes([c[0], c[1]])) }).collect();
                            let (mn, mx) = (idx.iter().min().copied().unwrap_or(0), idx.iter().max().copied().unwrap_or(0));
                            s += &format!("   indices (first {}): {:?} ... min {} max {} (of the first {})\n", idx.len().min(12), &idx[..idx.len().min(12)], mn, mx, idx.len());
                            if idx.iter().all(|&i| i == idx[0]) {
                                flags.push("ALL INDICES EQUAL (degenerate triangles)".into());
                            }
                        }
                        None => {
                            s += "   indices: BYTES NOT IN THE TRACE (reads zero until the GPU writes them)\n";
                            flags.push("index bytes absent".into());
                        }
                    }
                }
            }
            None if indexed => {
                s += "   index buffer: none bound\n";
                flags.push("INDEXED DRAW WITH NO INDEX BUFFER".into());
            }
            None => {}
        }
        // Vertex buffers.
        for (slot, v) in ls.vbs.iter().enumerate().filter(|(_, v)| v.0 != 0) {
            let class = self.mem.range(v.0, u64::from(v.1).max(1));
            let mut line = format!("   vertex buffer {slot} @{:#x} size {} stride {}: {}", v.0, v.1, v.2, class.label());
            if v.2 > 0 {
                let first = match call {
                    AnyCall::DrawInstanced(d) => u64::from(d.start_vertex),
                    AnyCall::DrawIndexedInstanced(d) => i64::from(d.base_vertex).max(0) as u64,
                    _ => 0,
                };
                match self.pass_bytes(v.0 + first * u64::from(v.2), u64::from(v.2).min(64) * 3) {
                    Some(b) => {
                        let n = b.len().min(v.2 as usize * 3).min(48);
                        line += &format!("; first bytes as f32: {}; raw hex of vertex 0: {}", f32s(&b[..n & !3]), b[..(v.2 as usize).min(b.len())].iter().map(|x| format!("{x:02x}")).collect::<String>());
                    }
                    None => line += "; BYTES NOT IN THE TRACE",
                }
            }
            s += &(line + "\n");
        }
        // Root state the shaders read.
        for (i, c) in ls.gfx.consts.iter().enumerate() {
            if c.iter().any(|&w| w != 0) {
                let n = c.iter().rposition(|&w| w != 0).map_or(0, |p| p + 1).min(12);
                let hexes: Vec<String> = c[..n].iter().map(|w| format!("{w:#x}")).collect();
                let fl: Vec<String> = c[..n].iter().map(|w| format!("{:.3}", f32::from_bits(*w))).collect();
                s += &format!("   root consts slot {i}: {} | as f32 {}\n", hexes.join(" "), fl.join(" "));
            }
        }
        for (i, &a) in ls.gfx.view.iter().enumerate().filter(|(_, a)| **a != 0) {
            let class = self.mem.range(a, 64);
            let first = self.pass_bytes(a, 64).map_or("bytes not in the trace".to_string(), |b| format!("first 16 f32: {}", f32s(&b)));
            s += &format!("   root view slot {i} @{a:#x}: {}; {first}\n", class.label());
            if matches!(class, RangeClass::NoData | RangeClass::Unmapped | RangeClass::Outside) {
                flags.push(format!("root view slot {i} has no data"));
            }
        }
        if let Some(d) = node.and_then(|n| self.node_dropped(n)) {
            s += &format!("   DROPPED: {d}\n");
            flags.push(format!("dropped: {d}"));
        }
        s += &format!("   flags: {}\n", if flags.is_empty() { "none".to_string() } else { flags.join("; ") });
        self.pass.blocks.push((node, s));
    }

    /// Prints the blocks with the flow edges of their nodes and a count of the flags.
    pub(super) fn pass_report(&mut self) {
        if self.flow.on || !self.pass.targets.is_empty() {
            let (without, with) = self.pass.layout_draws;
            self.line(format!("input layouts in frame 1: {with} draws use a pipeline that declares an input layout ({} distinct pipelines), {without} do not; the replay builds an empty Vulkan vertex input state for all of them", self.pass.layout_pipelines.len()));
        }
        if self.pass.targets.is_empty() {
            return;
        }
        let mut out = vec![String::new(), format!("== pass dump of frame 1 (TESSERA_DRY_PASS={:?}): {} draws ==", self.pass.targets.iter().map(|t| format!("{t:#x}")).collect::<Vec<_>>(), self.pass.blocks.len())];
        let mut by_flag: std::collections::BTreeMap<String, u64> = Default::default();
        for (node, text) in &self.pass.blocks {
            out.push(text.trim_end().to_string());
            if let Some(l) = text.lines().find(|l| l.starts_with("   flags: ")) {
                for f in l["   flags: ".len()..].split("; ") {
                    *by_flag.entry(f.to_string()).or_default() += 1;
                }
            }
            if let Some(n) = node {
                let mut edges: Vec<String> = self.node_edge_lines(*n).into_iter().map(|(bad, t)| format!("      {} {t}", if bad { "BAD" } else { "ok " })).collect();
                edges.sort_by_key(|l| !l.trim_start().starts_with("BAD"));
                let total = edges.len();
                out.push(format!("   flow edges: {total}"));
                out.extend(edges.into_iter().take(24));
                if total > 24 {
                    out.push(format!("      ... {} more", total - 24));
                }
            }
        }
        out.push("flags over the dumped draws:".into());
        for (f, n) in by_flag {
            out.push(format!("  {n:>5}  {f}"));
        }
        for l in out {
            self.line(l);
        }
    }
}
