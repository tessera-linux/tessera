//! Pipeline creation coverage: converts every `.dxil` of a folder and asks the driver to create a pipeline
//! from it. Nothing is run. Compute shaders get compute pipelines, vertex shaders a pipeline with a vertex
//! stage and no fragment stage, pixel shaders a pipeline with a constant vertex shader of ours, mesh shaders
//! a mesh pipeline without a fragment stage. Geometry shaders are not tried.
//!
//! No validation layer is installed, so "created" means "the driver accepted it".
//!
//! `cargo run --release --features dxil-spirv --example pipelines -- <dxil dir>`

#[path = "../tests/common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::time::Instant;

use ash::vk;
use common::Gpu;
use tessera_shaders::DxilSpirv;
use tessera_shaders::layout::Stage;

fn main() {
    let dir = std::env::args().nth(1).expect("dxil dir");
    let gpu = Gpu::new().expect("device");
    println!("device {}", gpu.name);
    let mut layouts: BTreeMap<u32, common::VkLayout> = BTreeMap::new();
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "dxil"))
        .collect();
    files.sort();
    // (stage) -> (tried, created)
    let mut counts: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut errors: BTreeMap<String, u32> = BTreeMap::new();
    let mut convert_failed = 0;
    let t = Instant::now();
    for p in &files {
        let bytes = std::fs::read(p).unwrap();
        let Ok(spirv) = DxilSpirv.convert_bytes(&bytes) else {
            convert_failed += 1;
            continue;
        };
        let imm = 32 - spirv.usage.immediate_samplers.leading_zeros();
        let layout = layouts
            .entry(imm)
            .or_insert_with(|| gpu.layout(tessera_shaders::Layout::HEAP_DESCRIPTORS, imm).expect("layout"));
        let (label, r) = match spirv.stage {
            Stage::Compute => ("compute", gpu.compute_pipeline(layout, &spirv)),
            Stage::Vertex => ("vertex (no fragment stage)", gpu.graphics_pipeline(layout, Some(&spirv), None, None)),
            Stage::Pixel => ("pixel (with constant vertex shader)", gpu.graphics_pipeline(layout, None, Some(&spirv), None)),
            Stage::Mesh => ("mesh (no fragment stage)", gpu.graphics_pipeline(layout, None, None, Some(&spirv))),
            _ => continue,
        };
        let e = counts.entry(label.to_owned()).or_default();
        e.0 += 1;
        match r {
            Ok(pipe) => {
                e.1 += 1;
                // SAFETY: the pipeline was created above and is not used again.
                unsafe { gpu.device.destroy_pipeline(pipe, None) };
            }
            Err(err) => *errors.entry(format!("{label}: {err}")).or_default() += 1,
        }
    }
    println!("convert failed {convert_failed}, total time {:.1?}", t.elapsed());
    for (k, (tried, ok)) in &counts {
        println!("{k}: tried {tried}, created {ok}");
    }
    for (k, n) in &errors {
        println!("ERROR x{n}: {k}");
    }
    let _ = vk::Result::SUCCESS;
}
