//! `arch-run serve` end to end (JAM-727 decisions 124 and 125): the runner started by systemd as in production
//! (a plain unit, with the instances in `arch-run-instances.service`'s delegated cgroup: `Delegate=yes`,
//! `DelegateSubgroup=hold`, decisions 59, 70 and 134 to 136) and
//! driven through its socket with the client's own requests. They need root on Linux and systemd, so they are
//! ignored unless asked for:
//!
//! ```text
//! cargo build --target <arch>-unknown-linux-musl -p arch-run-probe
//! (cd ../crossdb && cargo build --release --target <arch>-unknown-linux-musl -p crossdb-server)
//! dotnet publish src/Hosts/Crossdock.Pim.Host -c Release -r linux-<x64|arm64> --self-contained -o <app>
//! arch/tools/arch-run/dotnet-runtime-libs.sh --arch <arch> <app>
//! sudo ARCH_RUN_PROBE=<probe> ARCH_RUN_SERVER=<crossdb-server> ARCH_RUN_APP=<app> \
//!   cargo test -p arch-run --test serve -- --ignored --test-threads 1
//! ```
//!
//! One at a time: every runner keeps its secrets in the fixed `/run/arch-run/secrets` (decision 77). Each test starts
//! its own runner as the unit `arch-run-test-<name>`, beside its instances unit `arch-run-test-<name>-instances`,
//! both installed in `/run/systemd/system` as a node installs them (decision 124 as amended), with its own state,
//! subnet and socket, and removes what it made: stopping the instances unit kills anything a failed test left.
#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

use arch_artifact::manifest::{ExtraSyscall, Manifest, Resources, Runtime};
use arch_artifact::{build, describe, keyfile, signed, store::Store};
use arch_run::api::{
    self, EventKind, Exit, InstanceId, Message, Reply, Request, Secret, Side, State, StatusEntry,
    Volume,
};
use arch_run::client;
use arch_run::runlog::{self, Body, Stream};
use arch_run::state::id_hex;
use crossdb_crypto::ed25519::SigningKey;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The probe's calls beyond the static-native list (decisions 117, 121 and 127), as recorded on each architecture.
#[cfg(target_arch = "x86_64")]
const PROBE_CALLS: &[(&str, &str)] = &[
    ("brk", "the allocator grows the heap (alloc)"),
    ("clock_nanosleep", "the sleep step"),
    ("close", "closes the files the read and ls steps open"),
    (
        "fcntl",
        "recorded in the probe's run of every step (decision 121)",
    ),
    (
        "fstat",
        "recorded in the probe's run of every step (decision 121)",
    ),
    ("getdents64", "the ls and procs steps list directories"),
    ("getpid", "abort raises SIGABRT at itself (crash)"),
    ("munmap", "the allocator returns memory"),
    ("open", "the read, ls and status steps open files"),
    ("read", "the read and status steps read files"),
    ("tkill", "abort raises SIGABRT at itself (crash)"),
    ("write", "the say, err and lines steps print"),
];
#[cfg(target_arch = "aarch64")]
const PROBE_CALLS: &[(&str, &str)] = &[
    ("brk", "the allocator grows the heap (alloc)"),
    ("clock_nanosleep", "the sleep step"),
    ("close", "closes the files the read and ls steps open"),
    (
        "fcntl",
        "recorded in the probe's run of every step (decision 127)",
    ),
    (
        "fstat",
        "recorded in the probe's run of every step (decision 127)",
    ),
    ("getdents64", "the ls and procs steps list directories"),
    ("getpid", "abort raises SIGABRT at itself (crash)"),
    ("munmap", "the allocator returns memory"),
    ("openat", "the read, ls and status steps open files"),
    ("read", "the read and status steps read files"),
    ("tkill", "abort raises SIGABRT at itself (crash)"),
    ("write", "the say, err and lines steps print"),
];

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(
        std::env::var(name).unwrap_or_else(|_| panic!("set {name}; see the file's header")),
    )
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{cmd:?} failed: {text}");
    text
}

fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join(rel)
}

/// One runner under systemd and what it was given.
struct Node {
    dir: PathBuf,
    unit: String,
    instances_unit: String,
    socket: PathBuf,
    args: Vec<String>,
    key: SigningKey,
    source: Store,
    ids: Vec<InstanceId>,
}

impl Node {
    /// A fresh node: a signing key it trusts, a source store, and `serve` running. `n` picks its subnet.
    fn new(name: &str, n: u8) -> Node {
        let dir =
            std::env::temp_dir().join(format!("arch-run-serve-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // As in the isolation tests: a binary every instance's user can reach.
        fs::copy(env!("CARGO_BIN_EXE_arch-run"), dir.join("arch-run")).unwrap();
        fs::set_permissions(dir.join("arch-run"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let key = keyfile::create(&dir.join("signing.key")).unwrap();
        fs::write(
            dir.join("trusted"),
            format!("{}\n", signed::hex(&key.public_key())),
        )
        .unwrap();
        let source = Store::open(&dir.join("source")).unwrap();
        let d = |p: &str| dir.join(p).to_string_lossy().into_owned();
        let args = vec![
            "serve".to_string(),
            "--trusted-keys".into(),
            d("trusted"),
            "--store".into(),
            d("store"),
            "--source".into(),
            d("source"),
            "--state".into(),
            d("state"),
            "--instance-subnet".into(),
            format!("10.252.{n}.0/28"),
            "--first-uid".into(),
            "3300000000".into(),
            "--max-instances".into(),
            "8".into(),
            "--socket".into(),
            d("api.sock"),
            "--instances-cgroup".into(),
            format!("/sys/fs/cgroup/system.slice/arch-run-test-{name}-instances.service"),
        ];
        let node = Node {
            socket: dir.join("api.sock"),
            unit: format!("arch-run-test-{name}"),
            instances_unit: format!("arch-run-test-{name}-instances"),
            dir,
            args,
            key,
            source,
            ids: vec![],
        };
        let _ = Command::new("systemctl")
            .args(["reset-failed", &node.unit, &node.instances_unit])
            .output();
        node.install_units();
        node.start_serve();
        node
    }

    /// Where a test's unit file goes: systemd's runtime unit directory, gone at reboot.
    fn unit_file(unit: &str) -> PathBuf {
        Path::new("/run/systemd/system").join(format!("{unit}.service"))
    }
    /// Installs the runner's unit and its instances unit (decisions 124 as amended and 134 to 136) and loads them.
    fn install_units(&self) {
        let exe = self.dir.join("arch-run").to_string_lossy().into_owned();
        fs::write(
            Node::unit_file(&self.instances_unit),
            format!(
                "[Unit]\nDescription=arch-run serve test instances {}\n\n[Service]\nExecStart={exe} hold\n\
                 Delegate=yes\nDelegateSubgroup=hold\n",
                self.instances_unit
            ),
        )
        .unwrap();
        let exec = std::iter::once(exe)
            .chain(self.args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        fs::write(
            Node::unit_file(&self.unit),
            format!(
                "[Unit]\nDescription=arch-run serve test {}\nWants={i}.service\nAfter={i}.service\n\n\
                 [Service]\nExecStart={exec}\n",
                self.unit,
                i = self.instances_unit
            ),
        )
        .unwrap();
        run(Command::new("systemctl").arg("daemon-reload"));
    }
    /// Starts the runner's unit, as systemd starts an installed runner, and waits until it answers.
    fn start_serve(&self) {
        let out = Command::new("systemctl")
            .args(["start", &self.unit])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "systemctl start {}: {}\n{}\n{}\n{}",
            self.unit,
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(
                &Command::new("systemctl")
                    .args(["status", "--no-pager", "-l", &self.unit])
                    .output()
                    .unwrap()
                    .stdout
            ),
            self.journal(),
            self.cgroup_dump()
        );
        let until = Instant::now() + Duration::from_secs(30);
        while Instant::now() < until {
            if client::exchange(&self.socket, &Request::Status(None)).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("serve did not answer within 30 s:\n{}", self.journal());
    }

    /// Stops `serve`; its instances run on in their own unit (decision 134).
    fn stop_serve(&self) {
        run(Command::new("systemctl").args(["stop", &self.unit]));
    }

    fn journal(&self) -> String {
        Command::new("journalctl")
            .args([
                "--no-pager",
                "-n",
                "60",
                "-o",
                "short-precise",
                "-u",
                &self.unit,
            ])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }

    /// Every cgroup under the unit's, with its type, processes and enabled controllers, for a failure message.
    fn cgroup_dump(&self) -> String {
        fn walk(dir: &Path, out: &mut String) {
            let read = |f: &str| {
                fs::read_to_string(dir.join(f))
                    .unwrap_or_else(|e| format!("({e})"))
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            out.push_str(&format!(
                "{}: type {}; procs [{}]; subtree_control [{}]\n",
                dir.display(),
                read("cgroup.type"),
                read("cgroup.procs"),
                read("cgroup.subtree_control")
            ));
            if let Ok(d) = fs::read_dir(dir) {
                let mut subs: Vec<PathBuf> = d
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                subs.sort();
                for sub in subs {
                    walk(&sub, out);
                }
            }
        }
        let mut out = String::new();
        for unit in [&self.unit, &self.instances_unit] {
            walk(
                &Path::new("/sys/fs/cgroup/system.slice").join(format!("{unit}.service")),
                &mut out,
            );
        }
        out
    }

    /// The instances unit's delegated cgroup.
    fn cgroup(&self) -> PathBuf {
        let rel = run(Command::new("systemctl").args([
            "show",
            "-p",
            "ControlGroup",
            "--value",
            &self.instances_unit,
        ]));
        Path::new("/sys/fs/cgroup").join(rel.trim().trim_start_matches('/'))
    }

    fn main_pid(&self) -> u32 {
        run(Command::new("systemctl").args(["show", "-p", "MainPID", "--value", &self.unit]))
            .trim()
            .parse()
            .unwrap()
    }

    fn ask(&self, r: Request) -> Reply {
        client::exchange(&self.socket, &r)
            .unwrap_or_else(|e| panic!("{r:?}: {e}\n{}", self.journal()))
    }

    fn status(&self, id: InstanceId) -> StatusEntry {
        match self.ask(Request::Status(Some(id))) {
            Reply::Status(mut s) if s.len() == 1 => s.remove(0),
            other => panic!("status: {other:?}"),
        }
    }

    fn start(
        &mut self,
        id: InstanceId,
        unit: &str,
        release: &str,
        volumes: Vec<Volume>,
        secrets: Vec<Secret>,
    ) -> Reply {
        self.ids.push(id);
        self.ask(Request::Start {
            id,
            unit: unit.into(),
            release: release.into(),
            volumes,
            secrets,
        })
    }

    fn started(&mut self, id: InstanceId, unit: &str, release: &str) -> (u32, [u8; 4]) {
        match self.start(id, unit, release, vec![], vec![]) {
            Reply::Started { pid, address, .. } => (pid, address),
            other => panic!("start {unit} {release}: {other:?}\n{}", self.journal()),
        }
    }

    /// Signs `spec` over the files in `files` and puts it in the source store.
    fn publish(&self, spec: Manifest, files: &Path) {
        let (unit, release) = (spec.unit.clone(), spec.release.clone());
        let m = build::from_dir(files, &self.source, spec).unwrap();
        let path = self.source.artifact_path(&unit, &release);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, signed::seal(&m, &self.key).unwrap()).unwrap();
    }

    /// A probe artifact, release `release`, running `args` with `memory_max` bytes.
    fn probe(&self, release: &str, memory_max: u64, args: &[&str]) {
        let files = self.dir.join("probe-files");
        if !files.exists() {
            fs::create_dir_all(&files).unwrap();
            fs::copy(env_path("ARCH_RUN_PROBE"), files.join("probe")).unwrap();
            fs::set_permissions(files.join("probe"), fs::Permissions::from_mode(0o555)).unwrap();
        }
        let spec = Manifest {
            unit: "probe-unit".into(),
            release: release.into(),
            runtime: Runtime::StaticNative,
            entry: "probe".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: vec![],
            resources: Resources {
                cpu_weight: 100,
                cpu_quota_us: 0,
                cpu_period_us: 100_000,
                memory_max,
                io_weight: 100,
                pids_max: 16,
            },
            ports: vec![],
            identity: "probe-unit.crossdock".into(),
            extra_syscalls: PROBE_CALLS
                .iter()
                .map(|(name, reason)| ExtraSyscall {
                    name: name.to_string(),
                    reason: reason.to_string(),
                })
                .collect(),
            files: vec![],
        };
        self.publish(spec, &files);
    }

    /// An artifact from a real service descriptor's `run:` section, release r1.
    fn publish_descriptor(&self, descriptor: &Path, files: &Path) {
        let d = arch_descriptor::parse(&fs::read(descriptor).unwrap()).unwrap();
        self.publish(describe::spec(&d, "r1").unwrap(), files);
    }

    /// Every event of `id` from the start of the runner's ring until one `done` accepts, within `secs`.
    fn events_until(
        &self,
        id: InstanceId,
        secs: u64,
        done: impl Fn(&EventKind) -> bool,
    ) -> Vec<EventKind> {
        let mut s = UnixStream::connect(&self.socket).unwrap();
        s.write_all(&api::encode(&Message::Request(Request::Watch { after: 0 })).unwrap())
            .unwrap();
        let until = Instant::now() + Duration::from_secs(secs);
        let mut seen = Vec::new();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "no matching event within {secs} s; saw {seen:?}\n{}",
                self.journal()
            );
            s.set_read_timeout(Some(left)).unwrap();
            let body = match api::read_frame(&mut s) {
                Ok(Ok(Some(b))) => b,
                other => panic!("watch: {other:?}; saw {seen:?}"),
            };
            if let Message::Event(e) = api::decode(&body, Some(Side::Runner)).unwrap()
                && e.id == id
            {
                let stop = done(&e.kind);
                seen.push(e.kind);
                if stop {
                    return seen;
                }
            }
        }
    }

    fn exited(&self, id: InstanceId, secs: u64) -> Exit {
        match self
            .events_until(id, secs, |k| matches!(k, EventKind::Exited(_)))
            .pop()
        {
            Some(EventKind::Exited(e)) => e,
            other => panic!("{other:?}"),
        }
    }

    /// The lines of an instance's run log for start `start`, and its exit if written.
    fn log(&self, id: InstanceId, start: u32) -> (Vec<(Stream, String)>, Exit) {
        let path = self
            .dir
            .join("state/logs")
            .join(id_hex(&id))
            .join(format!("{start}.cxl"));
        let read = runlog::read_file(&path).unwrap().unwrap();
        let mut lines = Vec::new();
        let mut exit = Exit::None;
        for rec in read.records {
            match rec.body {
                Body::Line { stream, bytes, .. } => {
                    lines.push((stream, String::from_utf8_lossy(&bytes).into_owned()))
                }
                Body::Exit(e) => exit = e,
                Body::Dropped(n) => panic!("{n} lines dropped"),
            }
        }
        (lines, exit)
    }

    fn remove(&self, id: InstanceId) {
        assert_eq!(self.ask(Request::Remove { id }), Reply::Ok(id));
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        for id in self.ids.clone() {
            let _ = client::exchange(&self.socket, &Request::Stop { id, grace_ms: 0 });
            let _ = client::exchange(&self.socket, &Request::Remove { id });
            let _ = fs::remove_dir_all(Path::new("/run/arch-run/secrets").join(id_hex(&id)));
        }
        // Stopping the instances unit kills whatever a failed test left in its cgroup (decision 136).
        let _ = Command::new("systemctl")
            .args(["stop", &self.unit, &self.instances_unit])
            .output();
        let _ = Command::new("systemctl")
            .args(["reset-failed", &self.unit, &self.instances_unit])
            .output();
        let _ = fs::remove_file(Node::unit_file(&self.unit));
        let _ = fs::remove_file(Node::unit_file(&self.instances_unit));
        let _ = Command::new("systemctl").arg("daemon-reload").output();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn stdout(lines: &[(Stream, String)]) -> Vec<&str> {
    lines
        .iter()
        .filter(|(s, _)| *s == Stream::Stdout)
        .map(|(_, l)| l.as_str())
        .collect()
}

/// One HTTP/1.1 GET; the status line, or the error.
fn get(address: [u8; 4], port: u16, path: &str) -> Result<String, String> {
    let a = std::net::SocketAddr::from((address, port));
    let mut s = std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2))
        .map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: instance\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    let mut text = String::new();
    s.read_to_string(&mut text).map_err(|e| e.to_string())?;
    Ok(text.lines().next().unwrap_or_default().to_string())
}

fn cgroup_value(dir: &Path, file: &str) -> String {
    fs::read_to_string(dir.join(file))
        .unwrap()
        .trim()
        .to_string()
}

/// Decision 25: no third-party container runtime is on the machine. CI removes their packages first.
#[test]
#[ignore = "needs root, systemd and the built binaries on Linux; see the file's header"]
fn no_container_runtime_is_installed_or_running() {
    const RUNTIMES: [&str; 6] = ["docker", "dockerd", "containerd", "runc", "crun", "podman"];
    let path = std::env::var("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    for d in [
        "/usr/local/sbin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
        "/sbin",
        "/bin",
    ] {
        dirs.push(PathBuf::from(d));
    }
    for name in RUNTIMES {
        for d in &dirs {
            assert!(
                !d.join(name).exists(),
                "{} is installed",
                d.join(name).display()
            );
        }
    }
    for e in fs::read_dir("/proc").unwrap().flatten() {
        if let Ok(comm) = fs::read_to_string(e.path().join("comm")) {
            let comm = comm.trim();
            assert!(
                !RUNTIMES.contains(&comm),
                "{comm} is running as pid {:?}",
                e.file_name()
            );
        }
    }
}

/// The Done when's first sentence: the .NET app and the static CrossDB binary each start from a signed artifact in
/// their own namespaces, with cgroup limits applied; the app serves HTTP and stops on SIGTERM.
#[test]
#[ignore = "needs root, systemd and the built binaries on Linux; see the file's header"]
fn the_app_and_crossdb_server_start_from_signed_artifacts() {
    let mut node = Node::new("apps", 1);
    let server_files = node.dir.join("server-files");
    fs::create_dir_all(&server_files).unwrap();
    fs::copy(
        env_path("ARCH_RUN_SERVER"),
        server_files.join("crossdb-server"),
    )
    .unwrap();
    fs::set_permissions(
        server_files.join("crossdb-server"),
        fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    node.publish_descriptor(
        &repo("crossdb/crates/crossdb-server/service.cxd"),
        &server_files,
    );
    node.publish_descriptor(
        &repo("src/Hosts/Crossdock.Pim.Host/service.cxd"),
        &env_path("ARCH_RUN_APP"),
    );
    let instances = node.cgroup().join("instances");
    // Decision 133: init passes through <state> and roots/ to its root; state files and logs stay root's.
    for (sub, mode) in [
        ("", 0o711),
        ("roots", 0o711),
        ("instances", 0o700),
        ("logs", 0o700),
    ] {
        let m = fs::metadata(node.dir.join("state").join(sub))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(m, mode, "<state>/{sub} is {m:o}");
    }

    // crossdb-server is still DB 1's empty main: it starts, exits 0, and its cgroup keeps its limits until remove.
    let server = [0x81; 16];
    node.started(server, "crossdb-server", "r1");
    assert_eq!(node.exited(server, 30), Exit::Code(0));
    let cg = instances.join(id_hex(&server));
    assert_eq!(cgroup_value(&cg, "memory.max"), (256u64 << 20).to_string());
    assert_eq!(cgroup_value(&cg, "pids.max"), "64");
    assert_eq!(cgroup_value(&cg, "memory.swap.max"), "0");
    node.remove(server);

    let app = [0x82; 16];
    let data = node.dir.join("data");
    fs::create_dir_all(&data).unwrap();
    let volume = Volume {
        host: data.to_string_lossy().into_owned(),
        mount: "/data".into(),
        read_only: false,
    };
    let (pid, address) = match node.start(app, "pim-host", "r1", vec![volume], vec![]) {
        Reply::Started { pid, address, .. } => (pid, address),
        other => panic!("start app: {other:?}\n{}", node.journal()),
    };
    for ns in ["mnt", "pid", "net", "user", "ipc", "uts"] {
        let theirs = fs::read_link(format!("/proc/{pid}/ns/{ns}")).unwrap();
        let ours = fs::read_link(format!("/proc/self/ns/{ns}")).unwrap();
        assert_ne!(theirs, ours, "the app shares the host's {ns} namespace");
    }
    let cg = instances.join(id_hex(&app));
    assert_eq!(cgroup_value(&cg, "memory.max"), (1u64 << 30).to_string());
    assert_eq!(cgroup_value(&cg, "pids.max"), "256");
    assert_eq!(cgroup_value(&cg, "cpu.weight"), "100");
    let until = Instant::now() + Duration::from_secs(120);
    let mut last = Err(String::new());
    while Instant::now() < until {
        last = get(address, 8101, "/health/live");
        if last.as_deref().is_ok_and(|l| l.contains(" 200 ")) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    assert!(
        last.as_deref().is_ok_and(|l| l.contains(" 200 ")),
        "GET /health/live: {last:?}\n{:?}",
        node.log(app, 1)
    );
    let items = get(address, 8101, "/api/pim/v1/items").unwrap();
    assert!(items.contains(" 200 "), "GET /api/pim/v1/items: {items}");

    assert_eq!(
        node.ask(Request::Stop {
            id: app,
            grace_ms: 30_000
        }),
        Reply::Ok(app)
    );
    assert_eq!(
        node.status(app).exit,
        Exit::Code(0),
        "the app stops cleanly on SIGTERM"
    );
    node.remove(app);
}

/// An artifact whose signature doesn't verify is refused, and the instance is forgotten (decision 108).
#[test]
#[ignore = "needs root, systemd and the built binaries on Linux; see the file's header"]
fn an_artifact_with_a_bad_signature_is_refused() {
    let mut node = Node::new("tamper", 2);
    node.probe("r1", 64 << 20, &["say", "never", "exit", "0"]);
    let path = node.source.artifact_path("probe-unit", "r1");
    let mut bytes = fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&path, bytes).unwrap();
    match node.start([0x83; 16], "probe-unit", "r1", vec![], vec![]) {
        Reply::Error { code, message } => {
            assert_eq!(code, "artifact-refused");
            assert!(message.contains("bad-signature"), "{message}");
        }
        other => panic!("a tampered artifact started: {other:?}"),
    }
    assert_eq!(node.ask(Request::Status(None)), Reply::Status(vec![]));
    node.ids.clear();
}

/// An instance over its memory limit is killed, and the runner reports `oom-killed` and the exit by SIGKILL.
#[test]
#[ignore = "needs root, systemd and the built binaries on Linux; see the file's header"]
fn an_oom_kill_is_reported() {
    let mut node = Node::new("oom", 3);
    node.probe("r1", 32 << 20, &["say", "before", "alloc", "256"]);
    let id = [0x84; 16];
    node.started(id, "probe-unit", "r1");
    let events = node.events_until(id, 60, |k| matches!(k, EventKind::Exited(_)));
    assert!(
        events
            .iter()
            .any(|k| matches!(k, EventKind::OomKilled { count } if *count >= 1)),
        "{events:?}"
    );
    assert_eq!(events.last(), Some(&EventKind::Exited(Exit::Signal(9))));
    assert!(node.status(id).oom_kills >= 1);
    node.remove(id);
}

/// The last lines before a crash are in the run log, with the exit by SIGABRT.
#[test]
#[ignore = "needs root, systemd and the built binaries on Linux; see the file's header"]
fn the_last_lines_before_a_crash_are_in_the_run_log() {
    let mut node = Node::new("crash", 4);
    node.probe(
        "r1",
        64 << 20,
        &["lines", "1000", "say", "last words", "crash"],
    );
    let id = [0x85; 16];
    node.started(id, "probe-unit", "r1");
    assert_eq!(node.exited(id, 30), Exit::Signal(6));
    let (lines, exit) = node.log(id, 1);
    let out = stdout(&lines);
    assert_eq!(out.len(), 1001);
    assert_eq!(out[999], "line 1000");
    assert_eq!(out[1000], "last words");
    assert_eq!(exit, Exit::Signal(6));
    // The same, as an operator reads it (decision 129).
    let printed = run(Command::new(node.dir.join("arch-run")).args([
        "log",
        "--state",
        &node.dir.join("state").to_string_lossy(),
        "--id",
        &id_hex(&id),
    ]));
    assert!(
        printed.contains("stdout  line 1000\nstdout  last words\nexit    signal 6\n"),
        "{printed}"
    );
    node.remove(id);
}

/// Stop (SIGTERM through init) and restart, with a secret read from `/run/secrets` on each start (decisions 17
/// and 77).
#[test]
#[ignore = "needs root, systemd and the built binaries on Linux; see the file's header"]
fn stop_and_restart_with_a_secret() {
    let mut node = Node::new("restart", 5);
    node.probe(
        "r1",
        64 << 20,
        &["read", "/run/secrets/token", "say", "up", "sleep", "600000"],
    );
    let id = [0x86; 16];
    let secret = Secret {
        name: "token".into(),
        // The probe's read step prints the file as it is; the newline ends the line before "up".
        value: b"not-a-real-secret\n".to_vec(),
    };
    assert!(matches!(
        node.start(id, "probe-unit", "r1", vec![], vec![secret]),
        Reply::Started { .. }
    ));
    let wait_up = |start: u32| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let (lines, _) = node.log(id, start);
            if stdout(&lines).contains(&"up") {
                return lines;
            }
            assert!(
                Instant::now() < until,
                "no \"up\" in start {start}: {lines:?}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    assert_eq!(stdout(&wait_up(1)), ["not-a-real-secret", "up"]);
    assert_eq!(
        node.ask(Request::Stop {
            id,
            grace_ms: 10_000
        }),
        Reply::Ok(id)
    );
    let s = node.status(id);
    assert_eq!((s.state, s.exit), (State::Exited, Exit::Signal(15)));

    assert!(matches!(
        node.ask(Request::Restart {
            id,
            grace_ms: 10_000
        }),
        Reply::Started { .. }
    ));
    assert_eq!(
        stdout(&wait_up(2)),
        ["not-a-real-secret", "up"],
        "the secret is there again"
    );
    let s = node.status(id);
    assert_eq!((s.state, s.restarts), (State::Running, 1));
    assert_eq!(
        node.ask(Request::Stop {
            id,
            grace_ms: 10_000
        }),
        Reply::Ok(id)
    );
    node.remove(id);
}

/// Instances outlive their runner in their own unit (decisions 70 and 134 to 136); systemd starts the runner's plain
/// unit again, and the runner reattaches and can stop them.
#[test]
#[ignore = "needs root, systemd and the built binaries on Linux; see the file's header"]
fn a_restarted_runner_reattaches_to_its_instances() {
    let mut node = Node::new("reattach", 6);
    node.probe("r1", 64 << 20, &["say", "up", "sleep", "600000"]);
    let id = [0x87; 16];
    let (pid, _) = node.started(id, "probe-unit", "r1");
    node.stop_serve();
    assert!(
        Path::new(&format!("/proc/{pid}")).exists(),
        "the instance survived its runner"
    );
    node.start_serve();
    let runner = fs::read_to_string(format!("/proc/{}/cgroup", node.main_pid())).unwrap();
    assert_eq!(
        runner.trim_end(),
        format!("0::/system.slice/{}.service", node.unit),
        "the runner is back in its own plain unit"
    );
    let instance = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    assert!(
        instance.starts_with(&format!(
            "0::/system.slice/{}.service/instances/",
            node.instances_unit
        )),
        "{instance}"
    );
    let s = node.status(id);
    assert_eq!((s.state, s.pid), (State::Running, pid), "{s:?}");
    assert_eq!(
        node.ask(Request::Stop {
            id,
            grace_ms: 10_000
        }),
        Reply::Ok(id)
    );
    assert_eq!(node.status(id).exit, Exit::Signal(15));
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    node.remove(id);
}
