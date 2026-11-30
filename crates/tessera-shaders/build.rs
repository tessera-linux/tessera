//! With feature `dxil-spirv`, adds the directory of libdxil-spirv-c-shared.so to the rpath of this
//! package's test, example and bench binaries. Binaries of other packages that link this crate need the
//! same rpath, or `LD_LIBRARY_PATH`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_FEATURE_DXIL_SPIRV").is_some()
        && let Some(dir) = std::env::var_os("DEP_DXIL_SPIRV_C_SHARED_DIR")
    {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.to_string_lossy());
    }
}
