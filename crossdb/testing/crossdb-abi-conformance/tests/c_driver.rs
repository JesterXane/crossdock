//! The C driver against the real library (DB 27 decisions 15, 16 and 42): builds `libcrossdb` with its test hooks,
//! compiles `driver/header_check.c` and `driver/conformance.c` with GCC (Linux) or MSVC `cl.exe` (Windows) under the
//! strict flags, then runs every `abi` case in both modes and compares the transcripts.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crossdb_abi_conformance::{Cases, Mode, Transcript, compare, load, plan, workspace_root};

/// `target/<profile>`: the ancestor of this test binary whose parent is the target directory (the binary sits
/// deeper under it, in `deps/` or `build/<package>/<hash>/out/` depending on Cargo's layout).
fn profile_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target"));
    let target = target.canonicalize().unwrap_or(target);
    let exe = exe.canonicalize().unwrap_or(exe);
    exe.ancestors()
        .find(|p| p.parent() == Some(target.as_path()))
        .expect("the test binary is under the target directory")
        .to_path_buf()
}

/// Builds the shared library with the test hooks, in this test's profile, and returns its directory.
fn build_library() -> PathBuf {
    let dir = profile_dir();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(workspace_root()).args([
        "build",
        "-p",
        "crossdb-ffi",
        "--features",
        "test-hooks",
        "--locked",
    ]);
    if dir.file_name().is_some_and(|n| n == "release") {
        cmd.arg("--release");
    }
    let status = cmd.status().expect("cargo runs");
    assert!(status.success(), "building crossdb-ffi failed");
    dir
}

fn include_dir() -> PathBuf {
    workspace_root().join("crates/crossdb-ffi/include")
}

fn driver(name: &str) -> PathBuf {
    workspace_root()
        .join("testing/crossdb-abi-conformance/driver")
        .join(name)
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("crossdb-abi-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("the scratch directory is created");
    d
}

/// Compiles one C file into `out`, linking the library when `lib` is given. Panics with the compiler's output.
#[cfg(not(windows))]
fn compile(source: &Path, out: &Path, lib: Option<&Path>) {
    let mut cmd = Command::new("gcc");
    cmd.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-pedantic", "-I"])
        .arg(include_dir())
        .arg(source)
        .arg("-o")
        .arg(out);
    if let Some(lib) = lib {
        cmd.arg("-L")
            .arg(lib)
            .arg("-lcrossdb")
            .arg(format!("-Wl,-rpath,{}", lib.display()));
    }
    let o = cmd.output().expect("gcc runs");
    assert!(
        o.status.success(),
        "gcc failed on {}:\n{}{}",
        source.display(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
}

/// The MSVC environment script, found through the Visual Studio installer's `vswhere.exe`.
#[cfg(windows)]
fn vcvars() -> PathBuf {
    let pf =
        std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    let vswhere = Path::new(&pf).join(r"Microsoft Visual Studio\Installer\vswhere.exe");
    let o = Command::new(&vswhere)
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .expect("vswhere runs");
    let root = String::from_utf8_lossy(&o.stdout).trim().to_string();
    assert!(!root.is_empty(), "no Visual Studio with the C++ tools");
    Path::new(&root).join(r"VC\Auxiliary\Build\vcvars64.bat")
}

#[cfg(windows)]
fn compile(source: &Path, out: &Path, lib: Option<&Path>) {
    let work = out.parent().expect("out has a directory");
    let link = lib
        .map(|l| format!(" \"{}\"", l.join("crossdb.dll.lib").display()))
        .unwrap_or_default();
    let script = work.join(format!(
        "build-{}.bat",
        out.file_stem().and_then(|s| s.to_str()).unwrap_or("c")
    ));
    std::fs::write(
        &script,
        format!(
            "@echo off\r\ncall \"{}\" >nul\r\ncl /nologo /std:c11 /W4 /WX /I \"{}\" \"{}\" /Fe:\"{}\" /Fo:\"{}\\\\\"{link}\r\n",
            vcvars().display(),
            include_dir().display(),
            source.display(),
            out.display(),
            work.display()
        ),
    )
    .expect("the build script is written");
    let o = Command::new("cmd")
        .arg("/C")
        .arg(&script)
        .output()
        .expect("cmd runs");
    assert!(
        o.status.success(),
        "cl failed on {}:\n{}{}",
        source.display(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    if let Some(lib) = lib {
        std::fs::copy(lib.join("crossdb.dll"), work.join("crossdb.dll"))
            .expect("the DLL is copied");
    }
}

fn exe(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

#[test]
fn the_header_compiles_alone_under_the_strict_flags() {
    let work = scratch("header");
    let out = exe(&work, "header_check");
    compile(&driver("header_check.c"), &out, None);
    let status = Command::new(&out).status().expect("header_check runs");
    assert!(status.success());
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn every_abi_case_passes_through_the_c_driver_in_both_modes() {
    let lib = build_library();
    let work = scratch("driver");
    let out = exe(&work, "conformance");
    compile(&driver("conformance.c"), &out, Some(&lib));
    let files = load().unwrap_or_else(|p| panic!("the abi cases read: {p:?}"));
    let cases = Cases::of(&files);
    let mut problems = Vec::new();
    for mode in Mode::ALL {
        let db = work.join(format!("db-{}", mode.name()));
        let script = plan(&cases, mode, &db).expect("the cases plan");
        let mut child = Command::new(&out)
            .env("RUST_BACKTRACE", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the driver starts");
        let mut stdin = child.stdin.take().expect("stdin");
        let writer = std::thread::spawn(move || {
            use std::io::Write;
            stdin.write_all(script.as_bytes())
        });
        let o = child.wait_with_output().expect("the driver finishes");
        writer
            .join()
            .expect("the writer thread")
            .expect("the script is written");
        let stdout = String::from_utf8_lossy(&o.stdout);
        if !o.status.success() {
            let stderr = String::from_utf8_lossy(&o.stderr);
            let reason: Vec<&str> = stderr
                .lines()
                .filter(|l| l.starts_with("conformance:"))
                .collect();
            problems.push(format!("{}: the driver failed: {reason:?}", mode.name()));
            continue;
        }
        match Transcript::read(&stdout) {
            Ok(t) => problems.extend(compare(&cases, mode, &t)),
            Err(e) => problems.push(format!("{}: {e}", mode.name())),
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
