fn main() {
    println!("cargo:rerun-if-changed=explorer.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=rust-explorer=/MANIFEST:EMBED");
        let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bin=rust-explorer=/MANIFESTINPUT:{root}/explorer.manifest");
    }
}
