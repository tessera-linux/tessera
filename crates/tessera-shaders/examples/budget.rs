//! CPU only (no Vulkan device): how many user data words each shader of a trace reads, per stage, and a
//! re-conversion check of the shaders that the cache lacks plus a sample of the others.
//!
//! `budget <trace> <data dir> [--threads n] [--sample k] [--spv-dir d] [--write-cache]`
//!
//! For every container of the trace the shader cache (`<data dir>/shaders`) is asked. A hit gives the stored
//! module and the translator's user data list. A miss is translated and converted now. The tool prints, per
//! stage, a histogram of "highest user data word + 1" twice: as the translator declares it (`UserData::index`)
//! and as the module reads it (push constant members). With `--sample k` every k-th hit is converted again
//! and its words are compared with the cached ones. `--spv-dir` receives the modules of misses and samples.
//! Nothing here touches the GPU. The container bytes stay in memory only.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use tessera_proto::chunk::{CHUNK_HEADER_BYTES, ChunkHeader, ChunkKind, ShaderEntries};
use tessera_proto::trace::{TRACE_HEADER_BYTES, TraceHeader};
use tessera_shaders::layout::Stage;
use tessera_shaders::spirv::{DxilToSpirv, push_constant_members};
use tessera_shaders::{Compiled, DxilSpirv, Layout, ShaderCache, spirv_key, translate};

fn containers(path: &str) -> Vec<([u8; 32], Vec<u8>)> {
    let mut f = std::fs::File::open(path).expect("open trace");
    let mut hb = vec![0u8; TRACE_HEADER_BYTES];
    f.read_exact(&mut hb).unwrap();
    let header = TraceHeader::decode(&hb).unwrap();
    let len = f.metadata().unwrap().len();
    let mut pos = u64::from(header.header_bytes);
    let mut out = Vec::new();
    let mut hbuf = [0u8; CHUNK_HEADER_BYTES];
    while pos < len {
        f.seek(SeekFrom::Start(pos)).unwrap();
        if f.read_exact(&mut hbuf).is_err() {
            break;
        }
        let Ok(h) = ChunkHeader::decode(&hbuf) else { break };
        if pos + h.total_bytes() > len {
            break;
        }
        if ChunkKind::from_u16(h.kind) == Some(ChunkKind::Shaders) {
            let mut payload = vec![0u8; h.stored_len as usize];
            f.read_exact(&mut payload).unwrap();
            for e in ShaderEntries::new(&payload).flatten() {
                out.push((e.header.hash, e.bytes.to_vec()));
            }
        }
        pos += h.total_bytes();
    }
    out.sort();
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

fn hex(h: &[u8; 32]) -> String {
    h[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Highest user data word read by the module, plus one, counted inside the stage's own block.
fn module_words(words: &[u32], stage: Stage) -> u32 {
    let base = Layout::user_data_word_offset(stage);
    push_constant_members(words)
        .into_iter()
        .filter(|&m| m >= Layout::ROOT_VIEW_SLOTS)
        .map(|m| m - Layout::ROOT_VIEW_SLOTS - base + 1)
        .max()
        .unwrap_or(0)
}

#[derive(Default)]
struct Stats {
    declared: BTreeMap<(String, u32), u32>,
    read: BTreeMap<(String, u32), u32>,
    misses: Vec<String>,
    sample_same: u32,
    sample_diff: Vec<String>,
    sample_failed: Vec<String>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let trace = args.first().expect("trace");
    let data = PathBuf::from(args.get(1).expect("data dir"));
    let (mut threads, mut sample, mut spv_dir, mut write_cache) = (3usize, 0usize, None, false);
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--threads" => {
                threads = args[i + 1].parse().unwrap();
                i += 1;
            }
            "--sample" => {
                sample = args[i + 1].parse().unwrap();
                i += 1;
            }
            "--spv-dir" => {
                spv_dir = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--write-cache" => write_cache = true,
            o => panic!("unknown argument {o}"),
        }
        i += 1;
    }
    if let Some(d) = &spv_dir {
        std::fs::create_dir_all(d).unwrap();
    }
    let list = containers(trace);
    println!("containers {}", list.len());
    let cache = ShaderCache::new(data.join("shaders"));
    let be = DxilSpirv;
    let name = be.name();
    println!("backend {name}, layout version {}", Layout::VERSION);
    let next = AtomicUsize::new(0);
    let stats = Mutex::new(Stats::default());
    std::panic::set_hook(Box::new(|_| {}));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    let Some((hash, bytes)) = list.get(n) else { break };
                    let key = spirv_key(bytes, &name);
                    let hit = cache.cache().get(&key).ok().flatten().and_then(|b| Compiled::from_bytes(&b));
                    let id = hex(hash);
                    let mut local = Stats::default();
                    let (hw, declared, read);
                    match hit {
                        Some(c) => {
                            hw = format!("{:?}", c.hw_stage);
                            declared = c.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
                            read = module_words(&c.spirv.words, c.spirv.stage);
                            if sample != 0 && n.is_multiple_of(sample) {
                                let again = translate(bytes).ok().and_then(|d| be.convert(&d).ok());
                                match again {
                                    Some(s2) if s2.words == c.spirv.words => {
                                        local.sample_same += 1;
                                        if let Some(d) = &spv_dir {
                                            std::fs::write(d.join(format!("sample-{id}-{hw}.spv")), s2.bytes()).unwrap();
                                        }
                                    }
                                    Some(_) => local.sample_diff.push(id.clone()),
                                    None => local.sample_failed.push(id.clone()),
                                }
                            }
                        }
                        None => {
                            let r = std::panic::catch_unwind(|| translate(bytes));
                            let Ok(Ok(dxil)) = r else {
                                local.misses.push(format!("{id}: translator failed"));
                                merge(&stats, local);
                                continue;
                            };
                            hw = format!("{:?}", dxil.shader.stage);
                            declared = dxil.shader.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
                            match std::panic::catch_unwind(|| be.convert(&dxil)) {
                                Ok(Ok(sp)) => {
                                    read = module_words(&sp.words, sp.stage);
                                    local.misses.push(format!("{id}: {hw} declared {declared} read {read}: converted"));
                                    if let Some(d) = &spv_dir {
                                        std::fs::write(d.join(format!("miss-{id}-{hw}.spv")), sp.bytes()).unwrap();
                                    }
                                    if write_cache {
                                        let c = Compiled {
                                            spirv: sp,
                                            hw_stage: dxil.shader.stage,
                                            user_data: dxil.shader.user_data.iter().map(|u| tessera_shaders::compiled::UserDataWord { index: u.index, slot: u.slot, root: u.root, dword: u.dword }).collect(),
                                            samplers: dxil.shader.samplers.clone(),
                                            root_cbvs: dxil.shader.root_cbvs.clone(),
                                            root_srvs: dxil.shader.root_srvs.clone(),
                                            root_uavs: dxil.shader.root_uavs.clone(),
                                        };
                                        let _ = cache.cache().put(&key, &c.to_bytes());
                                    }
                                }
                                Ok(Err(e)) => {
                                    read = 0;
                                    local.misses.push(format!("{id}: {hw} declared {declared}: {e}"));
                                }
                                Err(_) => {
                                    read = 0;
                                    local.misses.push(format!("{id}: {hw} declared {declared}: converter panicked"));
                                }
                            }
                        }
                    }
                    *local.declared.entry((hw.clone(), declared)).or_default() += 1;
                    if read > 0 || declared == 0 {
                        *local.read.entry((hw, read)).or_default() += 1;
                    }
                    merge(&stats, local);
                }
            });
        }
    });
    let st = stats.into_inner().unwrap();
    for (title, h) in [("declared by the translator (UserData::index + 1)", &st.declared), ("read by the module (push constant members)", &st.read)] {
        println!("\nhighest user data word + 1, {title}");
        let mut by: BTreeMap<&str, Vec<(u32, u32)>> = BTreeMap::new();
        for ((s, w), n) in h {
            by.entry(s).or_default().push((*w, *n));
        }
        for (s, v) in by {
            let total: u32 = v.iter().map(|x| x.1).sum();
            let max = v.iter().map(|x| x.0).max().unwrap_or(0);
            println!("  {s}: shaders {total}, max {max}, words:count {}", v.iter().map(|(w, n)| format!("{w}:{n}")).collect::<Vec<_>>().join(" "));
        }
    }
    println!("\ncache misses (translated and converted now): {}", st.misses.len());
    let mut m = st.misses;
    m.sort();
    for x in m {
        println!("  {x}");
    }
    if sample != 0 {
        println!("\nsample every {sample}: same words {}, different {:?}, failed {:?}", st.sample_same, st.sample_diff, st.sample_failed);
    }
}

fn merge(into: &Mutex<Stats>, from: Stats) {
    let mut g = into.lock().unwrap_or_else(|p| p.into_inner());
    for (k, v) in from.declared {
        *g.declared.entry(k).or_default() += v;
    }
    for (k, v) in from.read {
        *g.read.entry(k).or_default() += v;
    }
    g.misses.extend(from.misses);
    g.sample_same += from.sample_same;
    g.sample_diff.extend(from.sample_diff);
    g.sample_failed.extend(from.sample_failed);
}
