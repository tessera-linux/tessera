//! The linked backend without a GPU: conversion, usage reports, the disk cache and, when
//! `TESSERA_DXIL_DUMP` names a folder of `.dxil` files, conversion of all of them.
#![cfg(feature = "dxil-spirv")]

mod common;

use common::programs;
use tessera_shaders::spirv::{DxilToSpirv, push_constant_members};
use tessera_shaders::{Dxil, DxilSpirv, Layout, Origin, ShaderCache};

fn dxil(shader: victory_shader::emit::HostShader) -> Dxil {
    Dxil { shader }
}

#[test]
fn converted_compute_shader_reports_what_it_reads() {
    let shader = programs::alu_one_thread();
    let s = DxilSpirv.convert(&dxil(shader.clone())).unwrap();
    assert_eq!(s.words[0], 0x0723_0203, "SPIR-V magic");
    assert_eq!(s.workgroup, Some([1, 1, 1]));
    assert_eq!(s.usage.heap_sets, 1 << Layout::SET_UAV_RAW);
    assert!(s.usage.user_data);
    assert_eq!(s.usage.root_view_slots, 0);
    // Only user data words of the compute group are read: members start at ROOT_VIEW_SLOTS.
    let members = push_constant_members(&s.words);
    assert!(!members.is_empty());
    assert!(members.iter().all(|&m| (Layout::ROOT_VIEW_SLOTS..Layout::ROOT_VIEW_SLOTS + shader.user_data_dwords()).contains(&m)), "{members:?}");
}

#[test]
fn compute_may_read_the_whole_user_data_area_and_no_more() {
    // The table pointer sits in user data dwords 42 and 43 (the last of the 44 words the real trace needs).
    let shader = programs::alu_one_thread_with_table_at(42);
    assert!(shader.user_data.iter().any(|u| u.index >= Layout::USER_DATA_WORDS), "{:?}", shader.user_data);
    let s = DxilSpirv.convert(&dxil(shader)).expect("compute reads words past 24");
    let words = push_constant_members(&s.words);
    let top = words.iter().max().copied().unwrap();
    assert!((Layout::ROOT_VIEW_SLOTS + Layout::USER_DATA_WORDS..Layout::ROOT_VIEW_SLOTS + Layout::COMPUTE_USER_DATA_WORDS).contains(&top), "{words:?}");
    // One word past the 48 is refused (measured message: dxil-spirv's "Root constant CBV is accessed out of
    // bounds", from the word count set in dxil_spirv.rs, before our own check runs).
    let past = programs::alu_one_thread_with_table_at(48);
    assert!(DxilSpirv.convert(&dxil(past)).is_err(), "word 48 does not exist");
}

#[test]
fn backend_name_carries_version_and_commit() {
    let name = DxilSpirv.name();
    assert!(name.starts_with("dxil-spirv 2.79"), "{name}");
    assert!(name.contains('('), "{name}");
}

#[test]
fn shader_cache_with_the_real_backend() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ShaderCache::new(dir.path().join("shaders"));
    let container = b"stands in for a console container";
    let shader = programs::per_thread();
    let tr = |_: &[u8]| Ok(dxil(shader.clone()));
    let (first, o1) = cache.get_or_build_with(container, &DxilSpirv, tr).unwrap();
    let (second, o2) = cache.get_or_build_with(container, &DxilSpirv, tr).unwrap();
    assert_eq!((o1, o2), (Origin::Built, Origin::Cache));
    assert_eq!(first, second);
    assert_eq!(first.spirv.workgroup, Some([64, 1, 1]));
    assert_eq!(first.user_data.len(), shader.user_data.len());
}

#[test]
fn every_file_of_a_dump_converts() {
    let Some(dir) = std::env::var_os("TESSERA_DXIL_DUMP") else {
        eprintln!("TESSERA_DXIL_DUMP is not set; dump conversion not run");
        return;
    };
    let (mut n, mut failed) = (0, Vec::new());
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "dxil") {
            n += 1;
            if let Err(e) = DxilSpirv.convert_bytes(&std::fs::read(&p).unwrap()) {
                failed.push(format!("{}: {e}", p.file_name().unwrap().to_string_lossy()));
            }
        }
    }
    assert!(failed.is_empty(), "{} of {n} failed: {:?}", failed.len(), &failed[..failed.len().min(5)]);
}
