//! Links the rivals `build.sh` built into `build/`.
fn main() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("build");
    println!("cargo:rerun-if-changed={}", dir.join("librivals.a").display());
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=rivals");
    println!("cargo:rustc-link-arg={}", dir.join("isa-l.a").display());
    println!("cargo:rustc-link-lib=dylib=duckdb");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
    println!("cargo:rustc-link-lib=dylib=stdc++");
}
