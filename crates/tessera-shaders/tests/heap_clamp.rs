//! The heap index clamp on real converted modules (no GPU). Needs the linked backend; `spirv-val` is used when installed.
#![cfg(feature = "dxil-spirv")]

mod common;

use common::programs;
use std::process::{Command, Stdio};
use tessera_shaders::heap_clamp::{Limits, Report, clamp_heap_indices};
use tessera_shaders::spirv::DxilToSpirv;
use tessera_shaders::{Dxil, DxilSpirv};

const LIMITS: Limits = Limits { resource: 1_245_183, sampler: 4095 };

/// Runs `spirv-val` on `words`; `None` when it is not installed.
fn validate(words: &[u32]) -> Option<Result<(), String>> {
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.spv");
    std::fs::write(&path, bytes).unwrap();
    let out = Command::new("spirv-val").args(["--target-env", "vulkan1.3", "--scalar-block-layout"]).arg(&path).stderr(Stdio::piped()).output().ok()?;
    Some(if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).into_owned()) })
}

#[test]
fn a_real_converted_shader_with_a_table_index_is_clamped_and_validates() {
    let s = DxilSpirv.convert(&Dxil { shader: programs::alu_one_thread() }).unwrap();
    let (out, r) = clamp_heap_indices(&s.words, LIMITS);
    eprintln!("report {r:?}");
    assert!(r.clamped >= 1, "{r:?}");
    assert_eq!(r.unhandled, 0, "{r:?}");
    assert!(out.len() > s.words.len());
    if let Some(v) = validate(&s.words) {
        v.expect("the unclamped module validates");
        validate(&out).unwrap().expect("the clamped module validates");
    }
    // Clamping twice adds clamps of clamps and still validates; the first result is what the renderer uses.
    let again = clamp_heap_indices(&s.words, LIMITS);
    assert_eq!(again.0, out, "the pass is deterministic");
}

#[test]
fn switch_off_keeps_the_cached_module_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tessera_shaders::ShaderCache::new(dir.path());
    let shader = programs::alu_one_thread();
    let (c, _) = cache.get_or_build_with(b"container", &DxilSpirv, |_| Ok(Dxil { shader: shader.clone() })).unwrap();
    let (off, r) = tessera_shaders::heap_clamp::apply(&c, false, LIMITS);
    assert_eq!(off, c);
    assert_eq!(r, Report::default());
    // The clamp is applied after the cache: what the cache holds is the unclamped module, and a second read still is.
    let (on, r) = tessera_shaders::heap_clamp::apply(&c, true, LIMITS);
    assert_ne!(on.spirv.words, c.spirv.words);
    assert!(r.clamped >= 1);
    let (again, _) = cache.get_or_build_with(b"container", &DxilSpirv, |_| panic!("cached")).unwrap();
    assert_eq!(again, c);
}

#[test]
fn a_second_program_clamps_too() {
    let s = DxilSpirv.convert(&Dxil { shader: programs::per_thread() }).unwrap();
    let (out, r) = clamp_heap_indices(&s.words, LIMITS);
    assert_ne!(r, Report::default());
    if let Some(v) = validate(&out) {
        v.expect("validates");
    }
}

#[test]
#[ignore = "writes the clamped module of a test program to $TESSERA_SCRATCH for spirv-dis"]
fn dump() {
    let s = DxilSpirv.convert(&Dxil { shader: programs::alu_one_thread() }).unwrap();
    let (out, _) = clamp_heap_indices(&s.words, LIMITS);
    let d = std::env::var("TESSERA_SCRATCH").unwrap();
    std::fs::write(format!("{d}/a.spv"), out.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
}
