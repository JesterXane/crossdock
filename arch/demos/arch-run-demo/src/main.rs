//! The ARCH 59 visual demo (JAM-727 decisions 26 and 129 to 132): our own process runner, `arch-run`, on a plain
//! Linux machine with no container runtime. Every scene runs the real commands and prints each one before its
//! output.
//!
//! ```text
//! cd arch && cargo build -q -p arch-run-demo
//! target/debug/arch-run-demo setup          # as your own user: builds everything into /var/tmp/arch-run-demo
//! sudo target/debug/arch-run-demo --scene N # as root, N = 1 to 8, in order; `all` runs them all
//! sudo target/debug/arch-run-demo clean     # stops the runner and its instances and deletes the folder
//! ```
//!
//! 1. The machine: no container runtime installed or running, cgroup v2, and BFQ on the demo's disk so the kernel
//!    applies `io.weight` (decision 92).
//! 2. Build and sign: a signing key, and signed artifacts for crossdb-server, the PIM host and the probe.
//! 3. The runner, started by systemd as in production: the instances unit (`Delegate=yes`, `DelegateSubgroup=hold`)
//!    and the runner's own plain unit (decisions 134 to 136).
//! 4. crossdb-server and the app start from their artifacts, in their own namespaces with their cgroup limits, and
//!    the app answers HTTP.
//! 5. A tampered artifact is refused.
//! 6. An instance over its memory limit is killed, and the runner reports it.
//! 7. Two instances side by side: each sees only its own user, host name, processes, interfaces and files.
//! 8. The last lines before a crash are in the run log.
//!
//! `setup` needs cargo, the musl target of the pinned toolchain and the .NET SDK. The scenes need root, systemd and
//! a kernel with cgroup v2; on WSL, enable systemd in `/etc/wsl.conf`. A scene exits 0 only when every command did
//! what the scene expects, so a recording's exit code proves it.
#![forbid(unsafe_code)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DEMO: &str = "/var/tmp/arch-run-demo";
const UNIT: &str = "arch-run-demo";
const INSTANCES_UNIT: &str = "arch-run-demo-instances";
const SCENES: usize = 8;
const SERVER_ID: &str = "c0000000000000000000000000000001";
const APP_ID: &str = "c0000000000000000000000000000002";
const TAMPERED_ID: &str = "c0000000000000000000000000000003";
const OOM_ID: &str = "c0000000000000000000000000000004";
const A_ID: &str = "c0000000000000000000000000000005";
const B_ID: &str = "c0000000000000000000000000000006";
const CRASH_ID: &str = "c0000000000000000000000000000007";
const ALL_IDS: [&str; 7] = [SERVER_ID, APP_ID, TAMPERED_ID, OOM_ID, A_ID, B_ID, CRASH_ID];

/// The probe's calls beyond the static-native allow-list (decisions 121 and 127), with their reasons.
#[cfg(target_arch = "x86_64")]
const PROBE_CALLS: &[(&str, &str)] = &[
    ("brk", "the allocator grows the heap"),
    ("clock_nanosleep", "the sleep step"),
    ("close", "closes the files it reads"),
    ("fcntl", "recorded in the probe's run (decision 121)"),
    ("fstat", "recorded in the probe's run (decision 121)"),
    ("getdents64", "the ls and procs steps list directories"),
    ("getpid", "abort raises SIGABRT at itself"),
    ("munmap", "the allocator returns memory"),
    ("open", "the read and ls steps open files"),
    ("read", "the read steps read files"),
    ("tkill", "abort raises SIGABRT at itself"),
    ("write", "the say and lines steps print"),
];
#[cfg(target_arch = "aarch64")]
const PROBE_CALLS: &[(&str, &str)] = &[
    ("brk", "the allocator grows the heap"),
    ("clock_nanosleep", "the sleep step"),
    ("close", "closes the files it reads"),
    ("fcntl", "recorded in the probe's run (decision 127)"),
    ("fstat", "recorded in the probe's run (decision 127)"),
    ("getdents64", "the ls and procs steps list directories"),
    ("getpid", "abort raises SIGABRT at itself"),
    ("munmap", "the allocator returns memory"),
    ("openat", "the read and ls steps open files"),
    ("read", "the read steps read files"),
    ("tkill", "abort raises SIGABRT at itself"),
    ("write", "the say and lines steps print"),
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ok = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["setup"] => setup(),
        ["clean"] => {
            clean();
            true
        }
        ["all"] => (1..=SCENES).all(scene),
        ["--scene", n] => match n.parse::<usize>() {
            Ok(n) if (1..=SCENES).contains(&n) => scene(n),
            _ => usage(),
        },
        _ => usage(),
    };
    std::process::exit(if ok { 0 } else { 1 });
}

fn usage() -> ! {
    eprintln!("usage: arch-run-demo setup | --scene 1..{SCENES} | all | clean");
    std::process::exit(2);
}

// ---- printing and running ----

fn title(t: &str) {
    println!("\n\x1b[1m== {t}\x1b[0m");
}

fn note(t: &str) {
    println!("\x1b[2m{t}\x1b[0m");
}

fn fail(t: &str) -> bool {
    println!("\x1b[31mFAILED: {t}\x1b[0m");
    false
}

fn d(rel: &str) -> PathBuf {
    Path::new(DEMO).join(rel)
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// How a command is shown: the demo folder as `$D`, its binaries by name.
fn shown(program: &str, args: &[String]) -> String {
    let bin = format!("{DEMO}/bin/");
    let mut parts = vec![program.strip_prefix(&bin).unwrap_or(program).to_string()];
    parts.extend(args.iter().map(|a| {
        let a = a.replace(DEMO, "$D");
        if a.contains(' ') { format!("'{a}'") } else { a }
    }));
    parts.join(" ")
}

struct Out {
    code: i32,
    text: String,
}

/// Runs a command, printing it and its output; standard error is merged after standard output.
fn sh(program: &str, args: &[&str]) -> Out {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    note(&format!("$ {}", shown(program, &args)));
    let out = Command::new(program).args(&args).output();
    let (code, text) = match out {
        Ok(o) => (
            o.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        Err(e) => (-1, format!("{program}: {e}\n")),
    };
    for l in text.lines() {
        println!("  {}", l.replace(DEMO, "$D"));
    }
    Out { code, text }
}

/// Runs a command without printing it.
fn quiet(program: &str, args: &[&str]) -> Out {
    match Command::new(program).args(args).output() {
        Ok(o) => Out {
            code: o.status.code().unwrap_or(-1),
            text: format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        },
        Err(e) => Out {
            code: -1,
            text: e.to_string(),
        },
    }
}

/// A demo binary's path, always with `/`: the demo runs on Linux only, and its tests run on every CI leg.
fn bin(name: &str) -> String {
    format!("{DEMO}/bin/{name}")
}

fn socket() -> String {
    s(&d("api.sock"))
}

/// `arch-run <command> --socket S ...`.
fn client(command: &str, rest: &[&str]) -> Out {
    let sock = socket();
    let mut a = vec![command, "--socket", sock.as_str()];
    a.extend_from_slice(rest);
    sh(&bin("arch-run"), &a)
}

fn is_root() -> bool {
    fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|v| v.split_whitespace().nth(1))
        == Some("0")
}

// ---- setup (as the user) ----

fn arch() -> &'static str {
    std::env::consts::ARCH
}

fn musl() -> String {
    format!("{}-unknown-linux-musl", arch())
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn step(what: &str, cmd: &mut Command) -> bool {
    note(&format!("setup: {what}"));
    match cmd.status() {
        Ok(st) if st.success() => true,
        Ok(st) => fail(&format!("{what}: {st}")),
        Err(e) => fail(&format!("{what}: {e}")),
    }
}

/// Builds the runner, the artifact tool, the probe, crossdb-server and the app into the demo folder.
fn setup() -> bool {
    if is_root() {
        return fail("run setup as your own user; the scenes run as root");
    }
    let _ = fs::remove_dir_all(DEMO);
    for dir in [
        "",
        "bin",
        "files/server",
        "files/probe",
        "descriptors",
        "data",
    ] {
        if fs::create_dir_all(d(dir)).is_err() {
            return fail(&format!("make {}", s(&d(dir))));
        }
    }
    let target = d("target");
    let t = s(&target);
    let m = musl();
    let root = repo();
    let ok = step(
        "add the musl target",
        Command::new("rustup").args(["target", "add", &m]),
    ) && step(
        "build arch-run, arch-artifact and the probe (static, musl)",
        Command::new("cargo")
            .current_dir(root.join("arch"))
            .args(["build", "-q", "--release", "--locked", "--target", &m])
            .args([
                "-p",
                "arch-run",
                "-p",
                "arch-artifact",
                "-p",
                "arch-run-probe",
                "--target-dir",
                &t,
            ]),
    ) && step(
        "build crossdb-server (static, musl)",
        Command::new("cargo")
            .current_dir(root.join("crossdb"))
            .args([
                "build",
                "-q",
                "--release",
                "--locked",
                "--target",
                &m,
                "-p",
                "crossdb-server",
                "--target-dir",
                &t,
            ]),
    ) && step(
        "publish the PIM host, self-contained",
        Command::new("dotnet")
            .current_dir(&root)
            .args([
                "publish",
                "src/Hosts/Crossdock.Pim.Host",
                "-c",
                "Release",
                "--self-contained",
                "-v",
                "quiet",
            ])
            .args([
                "-r",
                if arch() == "aarch64" {
                    "linux-arm64"
                } else {
                    "linux-x64"
                },
            ])
            .args(["-o", &s(&d("app"))]),
    ) && step(
        "add the pinned C runtime and ICU to the app (decisions 112 to 118)",
        Command::new(root.join("arch/tools/arch-run/dotnet-runtime-libs.sh")).args([
            "--arch",
            arch(),
            &s(&d("app")),
        ]),
    );
    if !ok {
        return false;
    }
    let built = target.join(&m).join("release");
    let copies = [
        ("arch-run", d("bin/arch-run")),
        ("arch-artifact", d("bin/arch-artifact")),
        ("crossdb-server", d("files/server/crossdb-server")),
        ("arch-run-probe", d("files/probe/arch-run-probe")),
    ];
    for (name, to) in copies {
        if fs::copy(built.join(name), &to).is_err() {
            return fail(&format!("copy {name}"));
        }
        set_mode(&to, 0o555);
    }
    let _ = fs::remove_dir_all(&target);
    // Every instance's user must reach the runner binary and the files it links into roots.
    let _ = Command::new("chmod").args(["-R", "go+rX", DEMO]).status();
    note(&format!(
        "setup: done; run the scenes as root from {}",
        s(&root.join("arch"))
    ));
    true
}

fn set_mode(p: &Path, mode: u32) {
    let _ = Command::new("chmod")
        .arg(format!("{mode:o}"))
        .arg(p)
        .status();
}

// ---- scenes (as root) ----

fn scene(n: usize) -> bool {
    if !is_root() {
        return fail("the scenes run as root: sudo target/debug/arch-run-demo --scene N");
    }
    if !d("bin/arch-run").exists() {
        return fail("run `arch-run-demo setup` first, as your own user");
    }
    note(&format!("D={DEMO}"));
    match n {
        1 => scene_machine(),
        2 => scene_sign(),
        3 => scene_runner(),
        4 => scene_apps(),
        5 => scene_tampered(),
        6 => scene_oom(),
        7 => scene_isolation(),
        8 => scene_crash(),
        _ => unreachable!(),
    }
}

const RUNTIMES: [&str; 6] = ["docker", "dockerd", "containerd", "runc", "crun", "podman"];

fn scene_machine() -> bool {
    title("Scene 1: a plain Linux machine, no container runtime");
    let w = sh(
        "sh",
        &[
            "-c",
            "command -v docker dockerd containerd runc crun podman || echo none installed",
        ],
    );
    let mut ok = w.text.trim() == "none installed" || fail("a container runtime is on PATH");
    let running: Vec<String> = fs::read_dir("/proc")
        .map(|r| {
            r.flatten()
                .filter_map(|e| fs::read_to_string(e.path().join("comm")).ok())
                .map(|c| c.trim().to_string())
                .filter(|c| RUNTIMES.contains(&c.as_str()))
                .collect()
        })
        .unwrap_or_default();
    println!(
        "  container runtimes running: {}",
        if running.is_empty() {
            "none".into()
        } else {
            running.join(", ")
        }
    );
    ok &= running.is_empty() || fail("a container runtime is running");
    sh("uname", &["-sr"]);
    ok &= sh("stat", &["-fc", "%T", "/sys/fs/cgroup"]).text.trim() == "cgroup2fs"
        || fail("cgroup v2 is not mounted");

    title("I/O weighting: BFQ on the demo's disks (decision 92)");
    let src = quiet("findmnt", &["-no", "SOURCE", "-T", DEMO])
        .text
        .trim()
        .to_string();
    let dev = quiet("findmnt", &["-no", "MAJ:MIN", "-T", DEMO])
        .text
        .trim()
        .to_string();
    let disks = disks_under(&dev, 0);
    println!("  {DEMO} is on {src} ({dev}), disks {}", disks.join(" "));
    ok &= !disks.is_empty() || fail("no disk found under the demo's folder");
    sh("modprobe", &["bfq"]);
    for disk in &disks {
        let sched = format!("/sys/block/{disk}/queue/scheduler");
        sh("sh", &["-c", &format!("echo bfq > {sched}")]);
        ok &= sh("cat", &[&sched]).text.contains("[bfq]")
            || fail(&format!("bfq is not {disk}'s scheduler"));
    }
    ok
}

/// The names of the disks a block device `maj:min` writes to, as arch-run's io check finds them: a partition's whole
/// disk, and for a stacked device (device mapper, md) the disks under its `slaves`, down to disks with none.
fn disks_under(dev: &str, depth: usize) -> Vec<String> {
    let Ok(mut dir) = fs::canonicalize(format!("/sys/dev/block/{dev}")) else {
        return Vec::new();
    };
    if dir.join("partition").exists() {
        dir.pop();
    }
    let mut slaves: Vec<PathBuf> = fs::read_dir(dir.join("slaves"))
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    if slaves.is_empty() || depth > 16 {
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned());
        return name.into_iter().collect();
    }
    slaves.sort();
    let mut out: Vec<String> = Vec::new();
    for s in slaves {
        let Ok(d) = fs::read_to_string(s.join("dev")) else {
            continue;
        };
        for disk in disks_under(d.trim(), depth + 1) {
            if !out.contains(&disk) {
                out.push(disk);
            }
        }
    }
    out
}

/// A probe descriptor: `unit`, `memory`, the probe's `args`, and its extra calls.
fn probe_descriptor(unit: &str, memory: &str, args: &[&str]) -> String {
    let mut t = format!(
        "format: 3\nkind: service\nname: {unit}\ncontext: Test\nowner: arch\ntier: 3\nrun:\n  runtime: static-native\n  \
         entry: arch-run-probe\n  args:\n"
    );
    for a in args {
        t.push_str(&format!("    - {a}\n"));
    }
    t.push_str(&format!(
        "  cpu:\n    weight: 100\n    period: 100ms\n  memory: {memory}\n  io-weight: 100\n  pids: 16\n  identity: \
         {unit}.crossdock\n  syscalls:\n"
    ));
    for (name, reason) in PROBE_CALLS {
        t.push_str(&format!("    - name: {name}\n      reason: {reason}\n"));
    }
    t
}

fn build(descriptor: &Path, dir: &Path, release: &str) -> bool {
    let (desc, dir) = (s(descriptor), s(dir));
    let (key, source) = (s(&d("signing.key")), s(&d("source")));
    sh(
        &bin("arch-artifact"),
        &[
            "build",
            "--descriptor",
            &desc,
            "--dir",
            &dir,
            "--release",
            release,
            "--key",
            &key,
            "--source",
            &source,
        ],
    )
    .code
        == 0
}

/// The roots each probe of scene 7 tries to read: the other instance's root on the host.
fn root_of(id: &str) -> String {
    format!("{DEMO}/state/roots/{id}/arch-run-probe")
}

fn scene_sign() -> bool {
    title("Scene 2: build and sign the artifacts");
    let _ = fs::remove_file(d("signing.key"));
    let k = sh(
        &bin("arch-artifact"),
        &["keygen", "--out", &s(&d("signing.key"))],
    );
    let Some(public) = k.text.lines().last().map(str::to_string) else {
        return fail("keygen printed nothing");
    };
    if k.code != 0 || fs::write(d("trusted"), format!("{public}\n")).is_err() {
        return fail("keygen");
    }
    note("$ the public key is the node's trusted list: $D/trusted");
    let probes: [(&str, &str, &[&str]); 5] = [
        (
            "probe-a",
            "64MiB",
            &[
                "whoami",
                "hostname",
                "pid",
                "procs",
                "links",
                "ls",
                "/",
                "read",
                &root_of(B_ID),
                "sleep",
                "600000",
            ],
        ),
        (
            "probe-b",
            "64MiB",
            &[
                "whoami",
                "hostname",
                "pid",
                "procs",
                "links",
                "ls",
                "/",
                "read",
                &root_of(A_ID),
                "sleep",
                "600000",
            ],
        ),
        (
            "probe-oom",
            "32MiB",
            &[
                "say",
                "allocating 256 MiB",
                "alloc",
                "256",
                "say",
                "never printed",
            ],
        ),
        (
            "probe-crash",
            "64MiB",
            &["lines", "1000", "say", "last words", "crash"],
        ),
        ("probe-tampered", "64MiB", &["say", "never started"]),
    ];
    let mut ok = build(
        &repo().join("crossdb/crates/crossdb-server/service.cxd"),
        &d("files/server"),
        "r1",
    ) && build(
        &repo().join("src/Hosts/Crossdock.Pim.Host/service.cxd"),
        &d("app"),
        "r1",
    );
    for (unit, memory, args) in probes {
        let path = d("descriptors").join(format!("{unit}.cxd"));
        ok = ok
            && fs::write(&path, probe_descriptor(unit, memory, args)).is_ok()
            && build(&path, &d("files/probe"), "r1");
    }
    let cxa = s(&d("source/artifacts/crossdb-server/r1.cxa"));
    let shown = sh(
        &bin("arch-artifact"),
        &["show", "--trusted", &s(&d("trusted")), &cxa],
    );
    ok &= (shown.code == 0 && shown.text.contains("crossdb-server")) || fail("show");
    ok
}

fn serve_args() -> Vec<String> {
    let mut a = vec![bin("arch-run"), "serve".into()];
    for (flag, value) in [
        ("--trusted-keys", s(&d("trusted"))),
        ("--store", s(&d("store"))),
        ("--source", s(&d("source"))),
        ("--state", s(&d("state"))),
        ("--instance-subnet", "10.253.0.0/28".into()),
        ("--first-uid", "3400000000".into()),
        ("--max-instances", "8".into()),
        ("--socket", socket()),
        (
            "--instances-cgroup",
            format!("/sys/fs/cgroup/system.slice/{INSTANCES_UNIT}.service"),
        ),
    ] {
        a.push(flag.into());
        a.push(value);
    }
    a
}

fn scene_runner() -> bool {
    title("Scene 3: the runner, started by systemd as in production");
    let arch_run = bin("arch-run");
    let hold = [
        "--unit",
        INSTANCES_UNIT,
        "--collect",
        "-p",
        "Delegate=yes",
        "-p",
        "DelegateSubgroup=hold",
        &arch_run,
        "hold",
    ];
    if sh("systemd-run", &hold).code != 0 {
        return fail("systemd-run (the instances unit)");
    }
    let wants = format!("Wants={INSTANCES_UNIT}.service");
    let after = format!("After={INSTANCES_UNIT}.service");
    let mut args = vec!["--unit", UNIT, "--collect", "-p", &wants, "-p", &after];
    let serve = serve_args();
    args.extend(serve.iter().map(String::as_str));
    if sh("systemd-run", &args).code != 0 {
        return fail("systemd-run (the runner)");
    }
    let until = Instant::now() + Duration::from_secs(30);
    while quiet(&bin("arch-run"), &["status", "--socket", &socket()]).code != 0 {
        if Instant::now() > until {
            sh("journalctl", &["--no-pager", "-n", "20", "-u", UNIT]);
            return fail("the runner did not answer within 30 s");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    sh(
        "systemctl",
        &["show", "-p", "ActiveState,MainPID,Delegate", UNIT],
    );
    sh(
        "systemctl",
        &[
            "show",
            "-p",
            "ActiveState,MainPID,Delegate,DelegateSubgroup",
            INSTANCES_UNIT,
        ],
    );
    let listed = sh("ls", &[&s(&unit_cgroup())]).text;
    listed.contains("hold") && listed.contains("instances") && client("status", &[]).code == 0
        || fail("the instances unit's cgroup or the runner's status")
}

/// The instances unit's delegated cgroup.
fn unit_cgroup() -> PathBuf {
    let cg = quiet(
        "systemctl",
        &["show", "-p", "ControlGroup", "--value", INSTANCES_UNIT],
    )
    .text;
    Path::new("/sys/fs/cgroup").join(cg.trim().trim_start_matches('/'))
}

/// Runs `arch-run watch` until an event line for `id` contains `until`, printing that instance's lines.
fn watch_until(id: &str, until: &str, secs: u64) -> bool {
    note(&format!(
        "$ arch-run watch --socket $D/api.sock   (lines for {id})"
    ));
    let Ok(mut child) = Command::new(bin("arch-run"))
        .args(["watch", "--socket", &socket()])
        .stdout(Stdio::piped())
        .spawn()
    else {
        return fail("watch");
    };
    let stdout = child.stdout.take().expect("piped");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut found = false;
    while let Ok(l) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if l.contains(id) {
            println!("  {l}");
            if l.contains(until) {
                found = true;
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    found || fail(&format!("no \"{until}\" event for {id} within {secs} s"))
}

/// The `pid` column of `arch-run status --id`.
fn pid_of(id: &str) -> Option<u32> {
    let t = quiet(
        &bin("arch-run"),
        &["status", "--socket", &socket(), "--id", id],
    )
    .text;
    t.lines().nth(1)?.split_whitespace().nth(4)?.parse().ok()
}

/// One HTTP/1.1 GET, printed as a command and its status line.
fn get(addr: &str, path: &str) -> Option<String> {
    let mut s =
        std::net::TcpStream::connect_timeout(&addr.parse().ok()?, Duration::from_secs(2)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: app\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut t = String::new();
    s.read_to_string(&mut t).ok()?;
    Some(t.lines().next()?.to_string())
}

fn scene_apps() -> bool {
    title("Scene 4: crossdb-server and the app start from signed artifacts");
    let mut ok = client(
        "start",
        &[
            "--id",
            SERVER_ID,
            "--unit",
            "crossdb-server",
            "--release",
            "r1",
        ],
    )
    .code
        == 0;
    ok &= watch_until(SERVER_ID, "exited", 30);
    note(
        "crossdb-server is still DB 1's empty main: it starts and exits 0. Its cgroup kept its limits:",
    );
    let cg = unit_cgroup().join("instances");
    let server_cg = s(&cg.join(SERVER_ID));
    sh(
        "sh",
        &[
            "-c",
            &format!(
                "cd {server_cg} && grep -H . memory.max memory.swap.max pids.max cpu.weight io.weight"
            ),
        ],
    );

    let volume = format!("{}:/data", s(&d("data")));
    let started = client(
        "start",
        &[
            "--id",
            APP_ID,
            "--unit",
            "pim-host",
            "--release",
            "r1",
            "--volume",
            &volume,
        ],
    );
    ok &= started.code == 0;
    let address = started
        .text
        .split_whitespace()
        .skip_while(|w| *w != "address")
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let Some(pid) = pid_of(APP_ID) else {
        return fail("no pid for the app");
    };
    title("The app's own namespaces and limits");
    let ns = "mnt pid net user ipc uts";
    sh(
        "sh",
        &[
            "-c",
            &format!(
                "for n in {ns}; do printf '%-5s host %-20s app %s\\n' $n $(readlink /proc/1/ns/$n) $(readlink /proc/{pid}/ns/$n); done"
            ),
        ],
    );
    for n in ns.split(' ') {
        let host = fs::read_link(format!("/proc/1/ns/{n}")).ok();
        ok &= host.is_some() && host != fs::read_link(format!("/proc/{pid}/ns/{n}")).ok()
            || fail(&format!("{n} is shared"));
    }
    let app_cg = s(&cg.join(APP_ID));
    let limits = sh(
        "sh",
        &[
            "-c",
            &format!(
                "cd {app_cg} && grep -H . memory.max memory.swap.max pids.max cpu.weight io.weight"
            ),
        ],
    );
    ok &= limits.text.contains("memory.max:1073741824") && limits.text.contains("pids.max:256")
        || fail("the app's limits");
    sh("ps", &["-o", "pid,user,rss,cmd", "-p", &pid.to_string()]);

    title("The app answers on its own address");
    let target = format!("{address}:8101");
    let until = Instant::now() + Duration::from_secs(120);
    let mut status = None;
    while Instant::now() < until {
        status = get(&target, "/health/live");
        if status.as_deref().is_some_and(|l| l.contains(" 200 ")) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    for path in ["/health/live", "/api/pim/v1/items"] {
        let line = if path == "/health/live" {
            status.clone()
        } else {
            get(&target, path)
        };
        note(&format!("$ GET http://{target}{path}"));
        println!("  {}", line.clone().unwrap_or_else(|| "no answer".into()));
        ok &= line.is_some_and(|l| l.contains(" 200 ")) || fail(&format!("GET {path}"));
    }
    client("status", &[]);
    ok
}

fn scene_tampered() -> bool {
    title("Scene 5: a tampered artifact is refused");
    let cxa = d("source/artifacts/probe-tampered/r1.cxa");
    let Ok(mut bytes) = fs::read(&cxa) else {
        return fail("read the artifact");
    };
    let at = bytes.len() - 1;
    bytes[at] ^= 1;
    if fs::write(&cxa, &bytes).is_err() {
        return fail("write the artifact");
    }
    note(&format!(
        "one bit flipped in the last byte of $D/source/artifacts/probe-tampered/r1.cxa (byte {at})"
    ));
    let trusted = s(&d("trusted"));
    let v = sh(
        &bin("arch-artifact"),
        &[
            "verify",
            "--trusted",
            &trusted,
            "--source",
            &s(&d("source")),
            &s(&cxa),
        ],
    );
    let r = client(
        "start",
        &[
            "--id",
            TAMPERED_ID,
            "--unit",
            "probe-tampered",
            "--release",
            "r1",
        ],
    );
    (v.code != 0
        && r.code != 0
        && r.text.contains("artifact-refused")
        && r.text.contains("bad-signature"))
        || fail("the tampered artifact was not refused")
}

fn scene_oom() -> bool {
    title("Scene 6: over its memory limit, an instance is killed and reported");
    let mut ok = client(
        "start",
        &["--id", OOM_ID, "--unit", "probe-oom", "--release", "r1"],
    )
    .code
        == 0;
    ok &= watch_until(OOM_ID, "exited", 60);
    let st = client("status", &["--id", OOM_ID]);
    ok &= st.text.contains("signal 9") || fail("not killed by SIGKILL");
    let log = sh(
        &bin("arch-run"),
        &["log", "--state", &s(&d("state")), "--id", OOM_ID],
    );
    ok &= log.text.contains("exit    signal 9") || fail("the run log's exit");
    ok
}

fn scene_isolation() -> bool {
    title("Scene 7: two instances side by side");
    let mut ok = true;
    for (id, unit) in [(A_ID, "probe-a"), (B_ID, "probe-b")] {
        ok &= client("start", &["--id", id, "--unit", unit, "--release", "r1"]).code == 0;
    }
    std::thread::sleep(Duration::from_secs(2));
    title("What the host sees: both, as unprivileged host users");
    let pids: Vec<String> = [A_ID, B_ID]
        .iter()
        .filter_map(|i| pid_of(i))
        .map(|p| p.to_string())
        .collect();
    ok &= pids.len() == 2 || fail("both running");
    sh("ps", &["-o", "pid,user,cmd", "-p", &pids.join(",")]);
    for (id, other) in [(A_ID, B_ID), (B_ID, A_ID)] {
        title(&format!(
            "What {} sees",
            if id == A_ID { "probe-a" } else { "probe-b" }
        ));
        let log = sh(
            &bin("arch-run"),
            &["log", "--state", &s(&d("state")), "--id", id],
        );
        // uid 1000 inside, its own host name, pid 2 of 2 processes, only lo and eth0, its own root, and the other's
        // root path is not there.
        ok &= (log.text.contains("stdout  uid 1000 gid 1000")
            && log.text.contains("stdout  2\nstdout  2\n")
            && log.text.contains("stdout  eth0 lo")
            && log.text.contains("stdout  denied NotFound"))
            || fail("isolation");
        note(&format!(
            "(it tried to read {}, the other instance's file on the host)",
            root_of(other).replace(DEMO, "$D")
        ));
    }
    for id in [A_ID, B_ID] {
        ok &= client("stop", &["--id", id, "--grace-ms", "2000"]).code == 0;
    }
    ok
}

fn scene_crash() -> bool {
    title("Scene 8: the last lines before a crash are in the run log");
    let mut ok = client(
        "start",
        &["--id", CRASH_ID, "--unit", "probe-crash", "--release", "r1"],
    )
    .code
        == 0;
    ok &= watch_until(CRASH_ID, "exited", 30);
    let state = s(&d("state"));
    note(&format!(
        "$ arch-run log --state $D/state --id {CRASH_ID} | tail -n 4"
    ));
    let log = quiet(
        &bin("arch-run"),
        &["log", "--state", &state, "--id", CRASH_ID],
    );
    let lines: Vec<&str> = log.text.lines().collect();
    for l in &lines[lines.len().saturating_sub(4)..] {
        println!("  {l}");
    }
    ok &= log
        .text
        .ends_with("stdout  line 1000\nstdout  last words\nexit    signal 6\n")
        || fail("the last lines");
    ok
}

/// Stops the runner and every demo instance, and deletes the demo folder.
fn clean() {
    if is_root() && d("bin/arch-run").exists() {
        for id in ALL_IDS {
            let _ = quiet(
                &bin("arch-run"),
                &["stop", "--socket", &socket(), "--id", id, "--grace-ms", "0"],
            );
            let _ = quiet(
                &bin("arch-run"),
                &["remove", "--socket", &socket(), "--id", id],
            );
        }
        // Stopping the instances unit kills whatever is left in its cgroup (decision 136).
        let _ = quiet("systemctl", &["stop", UNIT, INSTANCES_UNIT]);
        let _ = quiet("systemctl", &["reset-failed", UNIT, INSTANCES_UNIT]);
    }
    let _ = fs::remove_dir_all(DEMO);
    note(&format!("removed {DEMO}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_descriptors_make_valid_manifests() {
        let text = probe_descriptor(
            "probe-a",
            "64MiB",
            &["say", "last words", "read", &root_of(B_ID)],
        );
        let d = arch_descriptor::parse(text.as_bytes()).unwrap();
        let m = arch_artifact::describe::spec(&d, "r1").unwrap();
        assert_eq!(m.args, ["say", "last words", "read", &root_of(B_ID)]);
        assert_eq!(m.resources.memory_max, 64 << 20);
        assert_eq!(m.extra_syscalls.len(), PROBE_CALLS.len());
    }

    #[test]
    fn commands_are_shown_with_the_demo_folder_as_d() {
        let args = vec![
            "--state".to_string(),
            format!("{DEMO}/state"),
            "two words".into(),
        ];
        assert_eq!(
            shown(&bin("arch-run"), &args),
            "arch-run --state $D/state 'two words'"
        );
    }
}
