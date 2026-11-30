//! Converts every `.dxil` of a folder with the linked backend and tessera's layout; writes the SPIR-V to
//! an output folder (outside the repository) and prints counts and the distinct failure messages.
//!
//! `cargo run --release --features dxil-spirv --example coverage -- <dxil dir> <out dir>`

use std::collections::BTreeMap;
use std::time::Instant;

use tessera_shaders::DxilSpirv;
use tessera_shaders::layout::Stage;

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
    out.chars().take(300).collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("dxil dir");
    let out = args.next().expect("out dir");
    std::fs::create_dir_all(&out).unwrap();
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "dxil"))
        .collect();
    files.sort();
    let (mut ok, mut failed) = (0, 0);
    let mut fails: BTreeMap<String, u32> = BTreeMap::new();
    let mut stages: BTreeMap<String, u32> = BTreeMap::new();
    let mut sets = [0u32; 10];
    let (mut max_root, mut uses_ud, mut sys_used) = (0u32, 0u32, [0u32; 3]);
    let mut max_member = 0u32;
    let (mut waves, mut varying): (BTreeMap<u32, u32>, u32) = (BTreeMap::new(), 0);
    let mut hist: BTreeMap<(String, u32), u32> = BTreeMap::new();
    let t = Instant::now();
    for p in &files {
        let bytes = std::fs::read(p).unwrap();
        match DxilSpirv.convert_bytes(&bytes) {
            Ok(s) => {
                ok += 1;
                *stages.entry(format!("{:?}", s.stage)).or_default() += 1;
                for (i, c) in sets.iter_mut().enumerate() {
                    *c += (s.usage.heap_sets >> i) & 1;
                }
                max_root = max_root.max(32 - s.usage.root_view_slots.leading_zeros());
                uses_ud += s.usage.user_data as u32;
                *waves.entry(s.required_wave_size).or_default() += 1;
                varying += s.uses_subgroup_size as u32;
                let m = tessera_shaders::spirv::push_constant_members(&s.words);
                max_member = max_member.max(m.last().copied().unwrap_or(0));
                let base = tessera_shaders::Layout::user_data_word_offset(s.stage);
                let words = m.iter().filter(|&&x| x >= tessera_shaders::Layout::ROOT_VIEW_SLOTS).map(|x| x - tessera_shaders::Layout::ROOT_VIEW_SLOTS + 1 - base).max().unwrap_or(0);
                *hist.entry((format!("{:?}", s.stage), words)).or_default() += 1;
                for (i, c) in sys_used.iter_mut().enumerate() {
                    *c += (s.usage.system >> i) & 1;
                }
                let name = p.file_stem().unwrap().to_string_lossy().into_owned();
                std::fs::write(format!("{out}/{name}.spv"), s.bytes()).unwrap();
                let _ = Stage::Other;
            }
            Err(e) => {
                failed += 1;
                *fails.entry(normalise(&e.to_string())).or_default() += 1;
            }
        }
    }
    println!("files {}  converted {ok}  failed {failed}  in {:.2?}", files.len(), t.elapsed());
    println!("stages {stages:?}");
    println!("shaders reading heap set 0..9: {sets:?}");
    println!("highest root view slot + 1: {max_root}; shaders with user data: {uses_ud}; system t255/t254/u253: {sys_used:?}");
    println!("required subgroup size -> shaders: {waves:?}; shaders that read SubgroupSize: {varying}");
    println!("highest push member {max_member}; histogram of (highest user data word + 1): {hist:?}");
    for (m, n) in &fails {
        println!("FAIL x{n}: {m}");
    }
}
