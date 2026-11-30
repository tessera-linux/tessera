//! With feature `dxil-spirv`, adds the directory named by `DXIL_SPIRV_DIR` (the cmake build directory
//! of dxil-spirv) to the rpath of this package's binaries and tests, so they find the shared library
//! without `LD_LIBRARY_PATH`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=DXIL_SPIRV_DIR");
    if std::env::var_os("CARGO_FEATURE_DXIL_SPIRV").is_some()
        && let Some(dir) = std::env::var_os("DXIL_SPIRV_DIR")
    {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.to_string_lossy());
    }
}
