//! Finds the dxil-spirv shared library built outside this tree and links it (feature `link` only).
//!
//! The directory comes from `DXIL_SPIRV_DIR` (the cmake build directory that holds
//! `libdxil-spirv-c-shared.so`), else `$TESSERA_TOOLS_DIR/dxil-spirv/build`. The source tree is expected
//! next to the build directory (`<build>/../dxil_spirv_c.h`); when it is there, the header's API version
//! is checked against the one these declarations were written for.

use std::path::{Path, PathBuf};

const LIB: &str = "libdxil-spirv-c-shared.so";

fn help(why: &str) -> ! {
    eprintln!(
        "\nerror: {why}\n\n\
         dxil-spirv is built outside this repository. To build it:\n\n\
         \x20   git clone --recursive https://github.com/HansKristian-Work/dxil-spirv <src>\n\
         \x20   cmake -S <src> -B <src>/build -G Ninja -DCMAKE_BUILD_TYPE=Release\n\
         \x20   cmake --build <src>/build --target dxil-spirv-c-shared\n\n\
         Then set DXIL_SPIRV_DIR=<src>/build (or put the checkout at $TESSERA_TOOLS_DIR/dxil-spirv).\n\
         See crates/dxil-spirv-sys/README.md for the commit this was tested with.\n"
    );
    std::process::exit(1);
}

fn candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("DXIL_SPIRV_DIR") {
        let d = PathBuf::from(d);
        v.push(d.clone());
        v.push(d.join("build"));
    }
    if let Some(t) = std::env::var_os("TESSERA_TOOLS_DIR") {
        v.push(Path::new(&t).join("dxil-spirv").join("build"));
    }
    v
}

fn main() {
    if std::env::var_os("CARGO_FEATURE_LINK").is_none() {
        // Declarations only: nothing is linked, so nothing may call them.
        return;
    }
    println!("cargo:rerun-if-env-changed=DXIL_SPIRV_DIR");
    println!("cargo:rerun-if-env-changed=TESSERA_TOOLS_DIR");
    println!("cargo:rerun-if-changed=build.rs");
    let found = candidates().into_iter().find(|d| d.join(LIB).exists());
    let Some(dir) = found else {
        help(&format!(
            "{LIB} not found (looked in DXIL_SPIRV_DIR and $TESSERA_TOOLS_DIR/dxil-spirv/build)"
        ));
    };
    let dir = dir.canonicalize().unwrap_or(dir);
    println!("cargo:rerun-if-changed={}", dir.join(LIB).display());
    if let Ok(h) = std::fs::read_to_string(dir.join("..").join("dxil_spirv_c.h")) {
        let get = |name: &str| -> Option<u32> {
            h.lines()
                .find_map(|l| l.strip_prefix(&format!("#define {name} ")))
                .and_then(|v| v.trim().parse().ok())
        };
        let major = get("DXIL_SPV_API_VERSION_MAJOR");
        let minor = get("DXIL_SPV_API_VERSION_MINOR");
        if major != Some(2) || minor.is_none_or(|m| m < 79) {
            help(&format!(
                "dxil-spirv API version is {major:?}.{minor:?}; these declarations need 2.79 or newer"
            ));
        }
    }
    // The commit of the checkout next to the build directory, baked in for cache keys and logs.
    let commit = std::process::Command::new("git")
        .args(["-C", &dir.join("..").to_string_lossy(), "rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=DXIL_SPIRV_COMMIT={commit}");
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=dylib=dxil-spirv-c-shared");
    // The link argument above reaches only this package's own test binaries; dependents read the
    // directory as DEP_DXIL_SPIRV_C_SHARED_DIR (the `links` key) and add their own rpath.
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
    println!("cargo:dir={}", dir.display());
}
