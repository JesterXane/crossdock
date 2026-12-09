//! Links the shim and the static ICU4C libraries `build.sh` built into `build/`.
fn main() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("build");
    println!(
        "cargo:rerun-if-changed={}",
        dir.join("librvicu.a").display()
    );
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!(
        "cargo:rustc-link-search=native={}",
        dir.join("icu/lib").display()
    );
    println!("cargo:rustc-link-lib=static=rvicu");
    println!("cargo:rustc-link-lib=static=icuuc");
    println!("cargo:rustc-link-lib=static=icudata");
    println!("cargo:rustc-link-lib=dylib=stdc++");
}
