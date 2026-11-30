// The unix library is loaded by Wine from any directory. Its console-shader converter (libdxil-spirv-c-shared) is found
// beside it: `tools/build-native.sh` copies it there. Without this the loader would look at LD_LIBRARY_PATH, which the
// Wine start-up may not pass on to a `dlopen` made later.
fn main() {
    println!("cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN");
}
