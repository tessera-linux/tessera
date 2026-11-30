//! Without dxil-spirv the replay still rebuilds memory, translates lists and mirrors descriptors; draws
//! are counted as dropped and the failed pipelines are reported. Needs a Vulkan device (skips without).
#![cfg(not(feature = "dxil-spirv"))]

use tessera_render::replay::{ReplayOptions, Replayer};

#[test]
fn draws_are_counted_as_dropped_and_the_pipeline_failure_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, _) = tessera_render::scenes::scene("triangle").unwrap();
    let path = dir.path().join("t.tess");
    std::fs::write(&path, bytes).unwrap();
    let opts = ReplayOptions { images: true, data_dir: Some(dir.path().join("c")), ..Default::default() };
    let r = match Replayer::run(&path, &opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("SKIP: {e}");
            return;
        }
    };
    let frames: Vec<_> = r.frames.iter().filter(|f| f.index > 0).collect();
    assert_eq!(frames.len(), 3);
    for f in frames {
        let s = f.stats.get();
        assert_eq!((s.draws, s.issued, s.dropped), (2, 0, 2));
        assert_eq!(s.records, 28);
        assert!(f.descriptors.slots_compared > 0);
    }
    assert!(r.failures.iter().any(|m| m.contains("not linked")), "{:?}", r.failures);
    assert!(r.memory.entries_applied > 0);
}
