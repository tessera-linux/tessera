//! The synthetic scenes replayed on this machine's GPU, each compared with the picture the scene
//! promises. Needs `--features dxil-spirv` (and `DXIL_SPIRV_DIR` at build time); without a Vulkan device
//! the tests print a reason and pass.
#![cfg(feature = "dxil-spirv")]

use std::sync::Mutex;
use tessera_proto::PageClass;
use tessera_render::replay::{ReplayOptions, Replayer, RunReport};
use tessera_render::scenes::{ExpectedFrame, scene};

/// One replay at a time: each makes a device, a pool and fixed address ranges.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn run(name: &str, opts: ReplayOptions) -> Option<(RunReport, Vec<ExpectedFrame>)> {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let (bytes, expected) = scene(name).unwrap();
    let path = dir.path().join(format!("{name}.tess"));
    std::fs::write(&path, bytes).unwrap();
    let opts = ReplayOptions { images: true, data_dir: Some(dir.path().join("cache")), ..opts };
    match Replayer::run(&path, &opts) {
        Ok(r) => Some((r, expected)),
        Err(e) if e.to_string().contains("Vulkan") || e.to_string().contains("device") => {
            eprintln!("SKIP {name}: {e}");
            None
        }
        Err(e) => panic!("{name}: {e}"),
    }
}

fn check(name: &str, r: &RunReport, expected: &[ExpectedFrame]) {
    assert!(r.failures.is_empty(), "{name}: {:?}", r.failures);
    let frames: Vec<_> = r.frames.iter().filter(|f| f.index > 0).collect();
    assert_eq!(frames.len(), expected.len(), "{name}: frames");
    for (f, e) in frames.iter().zip(expected) {
        let img = f.image.as_ref().unwrap_or_else(|| panic!("{name}: frame {} has no image", f.index));
        assert_eq!((img.width, img.height), (e.width, e.height), "{name}");
        let wrong = img.pixels.chunks(4).zip(e.rgba.chunks(4)).filter(|(a, b)| a != b).count();
        assert_eq!(wrong, 0, "{name}: frame {}: {wrong} pixels differ", f.index);
        let s = f.stats.get();
        assert_eq!(s.dropped, 0, "{name}: frame {} dropped {} calls: {:?}", f.index, s.dropped, r.drop_reasons);
        assert_eq!(s.issued, s.draws + s.dispatches, "{name}: every draw and dispatch reached the GPU");
        assert!(f.gpu_wait_ns > 0, "{name}: the replay waited for the GPU (the title-draw timestamps may read zero ticks for a tiny scene)");
    }
}

#[test]
fn triangle_draws_the_expected_pictures() {
    let Some((r, e)) = run("triangle", ReplayOptions::default()) else { return };
    check("triangle", &r, &e);
    assert!(r.address.exact || std::env::var_os("CI").is_some(), "the title's own addresses were free");
}

#[test]
fn aliased_pages_show_the_same_bytes_and_a_remap_changes_one_address() {
    let Some((r, e)) = run("aliased", ReplayOptions::default()) else { return };
    check("aliased", &r, &e);
}

#[test]
fn a_dispatch_feeds_the_draw_after_it() {
    let Some((r, e)) = run("compute", ReplayOptions::default()) else { return };
    check("compute", &r, &e);
    assert!(r.frames.iter().any(|f| f.stats.get().dispatches == 1));
}

#[test]
fn grid_of_six_thousand_draws_matches_on_every_frame() {
    let Some((r, e)) = run("grid", ReplayOptions::default()) else { return };
    check("grid", &r, &e);
    let f = r.frames.iter().find(|f| f.index == 2).unwrap();
    // 1,000 view records, 200 of them changed since the frame before.
    assert_eq!((f.descriptors.slots_compared, f.descriptors.slots_changed, f.descriptors.records_rewritten), (1000, 200, 200));
    let s = f.stats.get();
    assert_eq!((s.draws, s.recordings), (6000, 4));
    assert!((47_000..=53_000).contains(&s.records), "{} list calls", s.records);
    assert_eq!(r.builds.1, 64, "64 pipelines built");
}

#[test]
fn the_fallback_offset_gives_the_same_pictures() {
    let Some((r, e)) = run("triangle", ReplayOptions { force_addr_offset: true, ..Default::default() }) else { return };
    assert!(!r.address.exact);
    check("triangle with an offset", &r, &e);
}

#[test]
fn class_v_pages_give_the_same_pictures() {
    let Some((r, e)) = run("aliased", ReplayOptions { class: PageClass::V, ..Default::default() }) else { return };
    check("aliased in class V", &r, &e);
}

#[test]
fn the_background_load_flag_runs_and_changes_no_picture() {
    let Some((r, e)) = run("triangle", ReplayOptions { load: 2, ..Default::default() }) else { return };
    check("triangle under load", &r, &e);
}
