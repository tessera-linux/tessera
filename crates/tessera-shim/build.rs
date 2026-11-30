fn main() {
    println!("cargo:rerun-if-changed=src/bottom_store.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        cc::Build::new()
            .file("src/bottom_store.c")
            // A data access can fault even in an optimized function with no calls.
            .flag("/EHa")
            .compile("tessera_bottom_store");
    }
}
