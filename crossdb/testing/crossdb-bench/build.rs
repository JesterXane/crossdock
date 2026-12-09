//! Records the compiler that built crossdb-bench, for the hardware fingerprint (DB 9, JAM-736; proof decision 7):
//! the output of `$RUSTC -V`, as the environment variable `CROSSDB_BENCH_RUSTC`. Cargo sets `RUSTC` for build
//! scripts to the compiler it uses.
#![forbid(unsafe_code)]

fn main() {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let version = std::process::Command::new(&rustc)
        .arg("-V")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=CROSSDB_BENCH_RUSTC={version}");
    println!("cargo:rerun-if-env-changed=RUSTC");
}
