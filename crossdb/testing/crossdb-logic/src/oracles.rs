//! Fetches and builds the reference engines that are built from source (decision Q): SQLite, from the pinned
//! amalgamation tarball, verified by SHA3-256 and compiled with the platform C compiler.
//!
//! Every tool is one on rule 12's CrossDB test-only list: `curl` downloads, `openssl dgst -sha3-256` verifies, `tar`
//! unpacks, and `cc` (Linux) or MSVC `cl.exe` (Windows, found through `vswhere.exe`) compiles. The result is cached
//! under `crossdb/target/oracles/` (or `CROSSDB_ORACLES_DIR`), so it is built once per machine.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The pinned SQLite release (decision Q).
pub const SQLITE_VERSION: &str = "3.55.0";
/// Its amalgamation tarball, as listed on <https://www.sqlite.org/download.html>.
pub const SQLITE_URL: &str = "https://www.sqlite.org/2026/sqlite-autoconf-3550000.tar.gz";
/// The tarball's size in bytes and SHA3-256, as published on the download page.
pub const SQLITE_SIZE: u64 = 3_418_982;
pub const SQLITE_SHA3_256: &str =
    "21ba795069fe2197759d1622c281c299e1953c6640c327bc5604e2b0a8367a27";
const SQLITE_DIR: &str = "sqlite-autoconf-3550000";

/// Compile-time options: no mutexes (one thread uses each process) and no extension loading (nothing outside the
/// amalgamation can run).
pub const SQLITE_DEFINES: [&str; 2] = ["SQLITE_THREADSAFE=0", "SQLITE_OMIT_LOAD_EXTENSION"];

/// Where built oracles live: `CROSSDB_ORACLES_DIR`, or `crossdb/target/oracles`.
pub fn dir() -> PathBuf {
    match std::env::var_os("CROSSDB_ORACLES_DIR") {
        Some(d) => PathBuf::from(d),
        // `crossdb/testing/crossdb-logic` → `crossdb`, without `..` (which `cmd.exe` mishandles as a working directory).
        None => Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("the crate is two levels below the workspace")
            .join("target")
            .join("oracles"),
    }
}

/// The SQLite shell's path: `CROSSDB_SQLITE` if set, otherwise where [`build_sqlite`] puts it.
pub fn sqlite_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CROSSDB_SQLITE") {
        return PathBuf::from(p);
    }
    let exe = if cfg!(windows) {
        "sqlite3.exe"
    } else {
        "sqlite3"
    };
    dir().join(format!("sqlite-{SQLITE_VERSION}")).join(exe)
}

/// Whether a reference engine is required: with `CROSSDB_ORACLES_REQUIRED=1` (set in CI after the build step) a
/// missing engine fails the test instead of skipping it.
pub fn required() -> bool {
    std::env::var("CROSSDB_ORACLES_REQUIRED").is_ok_and(|v| v == "1")
}

/// Whether a PostgreSQL server is required: with `CROSSDB_PG_REQUIRED=1` (set in CI on the Linux legs, which install
/// one; approved 2026-12-09) a missing `CROSSDB_PG_ADDR` fails the PostgreSQL tests instead of skipping them.
pub fn pg_required() -> bool {
    std::env::var("CROSSDB_PG_REQUIRED").is_ok_and(|v| v == "1")
}

fn run(cmd: &mut Command, what: &str) -> io::Result<Vec<u8>> {
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("{what}: could not start {:?}: {e}", cmd.get_program()),
        )
    })?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "{what} failed ({}):\n{}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(out.stdout)
}

/// The SHA3-256 of a file, by `openssl dgst -sha3-256 -r`, which prints `<hex> *<name>`.
pub fn sha3_256(file: &Path) -> io::Result<String> {
    let out = run(
        Command::new("openssl")
            .args(["dgst", "-sha3-256", "-r"])
            .arg(file),
        "openssl dgst",
    )?;
    let text = String::from_utf8_lossy(&out);
    let hex = text
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other(format!(
            "unexpected openssl output: {text}"
        )));
    }
    Ok(hex)
}

/// Downloads the tarball to `dest` unless a verified copy is there, and verifies size and SHA3-256.
fn fetch(dest: &Path) -> io::Result<()> {
    if !dest.exists() {
        let part = dest.with_extension("part");
        run(
            Command::new("curl")
                .args([
                    "--fail",
                    "--silent",
                    "--show-error",
                    "--location",
                    "--proto",
                    "=https",
                ])
                .args(["--output"])
                .arg(&part)
                .arg(SQLITE_URL),
            "curl",
        )?;
        fs::rename(&part, dest)?;
    }
    let size = fs::metadata(dest)?.len();
    let hash = sha3_256(dest)?;
    if size != SQLITE_SIZE || hash != SQLITE_SHA3_256 {
        let _ = fs::remove_file(dest);
        return Err(io::Error::other(format!(
            "{} does not match the pinned release: {size} bytes, SHA3-256 {hash}; expected {SQLITE_SIZE} bytes, \
             SHA3-256 {SQLITE_SHA3_256}",
            dest.display()
        )));
    }
    Ok(())
}

/// Builds the SQLite shell if it is not built yet, and returns its path. Prints progress to stderr.
pub fn build_sqlite() -> io::Result<PathBuf> {
    let out_dir = dir().join(format!("sqlite-{SQLITE_VERSION}"));
    let exe = out_dir.join(if cfg!(windows) {
        "sqlite3.exe"
    } else {
        "sqlite3"
    });
    if exe.exists() {
        return Ok(exe);
    }
    let downloads = dir().join("downloads");
    fs::create_dir_all(&downloads)?;
    let tarball = downloads.join(format!("{SQLITE_DIR}.tar.gz"));
    eprintln!("fetching and verifying {SQLITE_URL}");
    fetch(&tarball)?;

    // Unpack into a fresh directory, from inside it, so the archive path never reaches tar as `C:...` (GNU tar
    // reads a colon as a remote host).
    let work = dir().join(format!("build-sqlite-{SQLITE_VERSION}"));
    if work.exists() {
        fs::remove_dir_all(&work)?;
    }
    fs::create_dir_all(&work)?;
    fs::copy(&tarball, work.join("src.tar.gz"))?;
    run(
        Command::new("tar")
            .args(["-xzf", "src.tar.gz"])
            .current_dir(&work),
        "tar",
    )?;
    let src = work.join(SQLITE_DIR);

    eprintln!("compiling SQLite {SQLITE_VERSION}");
    let built = if cfg!(windows) {
        compile_msvc(&src)?
    } else {
        compile_cc(&src)?
    };
    fs::create_dir_all(&out_dir)?;
    fs::copy(&built, &exe)?;
    fs::remove_dir_all(&work)?;
    eprintln!("built {}", exe.display());
    Ok(exe)
}

fn compile_cc(src: &Path) -> io::Result<PathBuf> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let mut cmd = Command::new(cc);
    cmd.arg("-O2");
    for d in SQLITE_DEFINES {
        cmd.arg(format!("-D{d}"));
    }
    cmd.args(["shell.c", "sqlite3.c", "-lm", "-o", "sqlite3"])
        .current_dir(src);
    run(&mut cmd, "cc")?;
    Ok(src.join("sqlite3"))
}

/// MSVC needs its environment from `vcvars64.bat`, so the compile runs from a batch file in the source directory.
fn compile_msvc(src: &Path) -> io::Result<PathBuf> {
    let vswhere = Path::new(
        &std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into()),
    )
    .join(r"Microsoft Visual Studio\Installer\vswhere.exe");
    let found = run(
        Command::new(&vswhere).args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ]),
        "vswhere",
    )?;
    let install = String::from_utf8_lossy(&found).trim().to_string();
    if install.is_empty() {
        return Err(io::Error::other(
            "vswhere found no Visual Studio with the C++ x64 tools",
        ));
    }
    let vcvars = Path::new(&install).join(r"VC\Auxiliary\Build\vcvars64.bat");
    let defines: String = SQLITE_DEFINES.iter().map(|d| format!(" /D{d}")).collect();
    let script = format!(
        "@echo off\r\ncall \"{}\" >NUL || exit /b 1\r\ncl /nologo /O2 /W0{defines} shell.c sqlite3.c /Fe:sqlite3.exe || exit /b 1\r\n",
        vcvars.display()
    );
    fs::write(src.join("build.bat"), script)?;
    run(
        Command::new("cmd")
            .args(["/D", "/C"])
            .arg(src.join("build.bat"))
            .current_dir(src),
        "cl",
    )?;
    Ok(src.join("sqlite3.exe"))
}
