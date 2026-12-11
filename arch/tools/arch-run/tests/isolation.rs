//! Isolation tests (JAM-727 decision 21): the real init stage, started by `spawn::launch` in six new namespaces, a
//! cgroup and a veth pair, running the static `arch-run-probe`, and `arch-run record` run on a signed probe artifact.
//! They need root on Linux, so they are ignored unless asked for:
//!
//! ```text
//! cargo build --target x86_64-unknown-linux-musl -p arch-run-probe
//! sudo ARCH_RUN_PROBE=<that binary> cargo test -p arch-run --test isolation -- --ignored --test-threads 1
//! ```
//!
//! Each test makes its own cgroup subtree under `/sys/fs/cgroup`, enabling the io controller at the root if it is not
//! (a throwaway CI machine or a WSL distro), and removes what it made. Like `serve`, each first checks that the kernel
//! applies `io.weight` on the disk the test writes to, and fails naming the requirement if not (decision 89): on WSL
//! they fail.
#![forbid(unsafe_code)]
#![cfg(target_os = "linux")]

use arch_artifact::manifest::Resources;
use arch_run::api::Exit;
use arch_run::cgroup::{Cgroup, Tree};
use arch_run::handoff::{Handoff, Net};
use arch_run::iosupport;
use arch_run::runlog::{self, Body, Header, Stream, Writer};
use arch_run::slots::{GATEWAY, INNER_INTERFACE, host_interface};
use arch_run::spawn::{self, Launched, Spec};
use arch_run::state::id_hex;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const UID_BASE: u32 = 3_000_000_000;

struct Rig {
    dir: PathBuf,
    cg_root: PathBuf,
    tree: Tree,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let probe = std::env::var("ARCH_RUN_PROBE")
            .expect("set ARCH_RUN_PROBE to the static arch-run-probe");
        let dir = std::env::temp_dir().join(format!("arch-run-iso-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("root");
        for d in ["tmp", "dev", "proc", "run/secrets"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::copy(&probe, root.join("probe")).unwrap();
        // The runner execs itself from a path every instance's user can reach: init runs as a host uid with no
        // rights in, say, a 0750 home directory holding the build output. In `serve` the path is /proc/self/exe.
        fs::copy(env!("CARGO_BIN_EXE_arch-run"), dir.join("arch-run")).unwrap();
        fs::set_permissions(dir.join("arch-run"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(root.join("probe"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let top = Path::new("/sys/fs/cgroup");
        let enabled = fs::read_to_string(top.join("cgroup.subtree_control")).unwrap();
        if !enabled.split_whitespace().any(|c| c == "io") {
            fs::write(top.join("cgroup.subtree_control"), "+io").unwrap();
        }
        let cg_root = top.join(format!("arch-run-iso-{name}-{}", std::process::id()));
        fs::create_dir_all(&cg_root).unwrap();
        let tree = Tree::adopt_at(cg_root.clone()).unwrap();
        let rig = Rig { dir, cg_root, tree };
        // Decision 89: on a kernel that doesn't apply io.weight (WSL, for one) the tests fail, naming the requirement.
        let devices = iosupport::devices_of(&[rig.dir.as_path()]).unwrap();
        if let Err(e) = iosupport::check_tree(&iosupport::Roots::default(), &rig.tree, &devices) {
            panic!("{e}");
        }
        rig
    }

    fn start(
        &self,
        id: [u8; 16],
        slot: u8,
        memory_max: u64,
        args: &[&str],
    ) -> (Launched, Cgroup, PathBuf, String) {
        let res = Resources {
            cpu_weight: 100,
            cpu_quota_us: 0,
            cpu_period_us: 100_000,
            memory_max,
            io_weight: 100,
            pids_max: 64,
        };
        let cg = self.tree.create(&id, &res).unwrap();
        let log_path = spawn::log_path(&self.dir, &id, 1);
        fs::create_dir_all(log_path.parent().unwrap()).unwrap();
        let header = Header {
            instance: id,
            start: 1,
            unit: "probe-unit".into(),
            release: "r1".into(),
            node: "test-node".into(),
        };
        let log = Writer::create_file(&log_path, &header).unwrap();
        let address = [10, 251, 0, slot];
        let host_if = host_interface(&id_hex(&id));
        let handoff = Handoff {
            hostname: "probe-unit".into(),
            root: self.dir.join("root").to_string_lossy().into_owned(),
            volumes: vec![],
            secrets: vec![],
            entry: "probe".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: vec![],
            uid: 1000,
            gid: 1000,
            net: Some(Net {
                interface: INNER_INTERFACE.into(),
                address,
                prefix: 32,
                gateway: GATEWAY,
            }),
            seccomp: vec![],
            record: false,
            log_max_bytes: 1 << 20,
        };
        let launched = spawn::launch(Spec {
            id,
            exe: self.dir.join("arch-run"),
            uid_base: UID_BASE + slot as u32 * 65_536,
            address,
            host_interface: host_if.clone(),
            handoff,
            log,
            cgroup: &cg,
        })
        .unwrap();
        let mut launched = launched;
        // Decision 105: the entry's host pid, then the go-ahead. A setup failure is left for `finish` to show.
        if let spawn::EntryStart::Running(pid) =
            launched.await_entry(Duration::from_secs(30)).unwrap()
        {
            assert_ne!(
                pid,
                launched.init.pid() as u32,
                "the entry is init's child, not init"
            );
        }
        (launched, cg, log_path, host_if)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
        for sub in ["runner", "instances"] {
            if let Ok(d) = fs::read_dir(self.cg_root.join(sub)) {
                for e in d.flatten() {
                    let _ = fs::remove_dir(e.path());
                }
            }
            let _ = fs::remove_dir(self.cg_root.join(sub));
        }
        let _ = fs::remove_dir(&self.cg_root);
    }
}

/// Waits for init to end, reaps it, removes the host link, and reads the log: the lines and the exit.
fn finish(
    l: Launched,
    cg: Cgroup,
    log: &Path,
    host_if: &str,
) -> (Vec<(Stream, String)>, Exit, String) {
    assert!(l.init.wait_exit(30_000).unwrap(), "init did not end");
    l.init.wait().unwrap();
    let mut l = l;
    let status = match l.rest_of_status() {
        Ok(all) => format!("{all:?}"),
        Err(e) => format!("{e}"),
    };
    spawn::remove_host_link(host_if).unwrap();
    let _ = cg.remove();
    let read = runlog::read_file(log).unwrap().unwrap();
    assert_eq!(read.torn_tail, 0);
    let mut lines = Vec::new();
    let mut exit = Exit::None;
    for rec in read.records {
        match rec.body {
            Body::Line { stream, bytes, .. } => {
                lines.push((stream, String::from_utf8(bytes).unwrap()))
            }
            Body::Exit(e) => exit = e,
            Body::Dropped(n) => panic!("{n} lines dropped"),
        }
    }
    (lines, exit, status)
}

fn stdout(lines: &[(Stream, String)]) -> Vec<&str> {
    lines
        .iter()
        .filter(|(s, _)| *s == Stream::Stdout)
        .map(|(_, l)| l.as_str())
        .collect()
}

#[test]
#[ignore = "needs root on Linux and ARCH_RUN_PROBE; see the file's header"]
fn the_entry_sees_only_its_own_user_host_name_processes_and_interfaces() {
    let rig = Rig::new("view");
    let (l, cg, log, host_if) = rig.start(
        [0x71; 16],
        2,
        256 << 20,
        &[
            "whoami",
            "hostname",
            "pid",
            "procs",
            "links",
            "ls",
            "/",
            "err",
            "to stderr",
            "exit",
            "7",
        ],
    );
    let (lines, exit, status) = finish(l, cg, &log, &host_if);
    assert_eq!(
        stdout(&lines),
        [
            "uid 1000 gid 1000",
            "probe-unit",
            "2",
            "2",
            "eth0 lo",
            "dev probe proc run tmp"
        ],
        "{status}"
    );
    assert!(lines.contains(&(Stream::Stderr, "to stderr".into())));
    assert_eq!(exit, Exit::Code(7));
}

#[test]
#[ignore = "needs root on Linux and ARCH_RUN_PROBE; see the file's header"]
fn the_last_lines_before_a_crash_are_in_the_log() {
    let rig = Rig::new("crash");
    let (l, cg, log, host_if) = rig.start(
        [0x72; 16],
        3,
        256 << 20,
        &["lines", "1000", "say", "last words", "crash"],
    );
    let (lines, exit, status) = finish(l, cg, &log, &host_if);
    let out = stdout(&lines);
    assert_eq!(out.len(), 1001, "{status}");
    assert_eq!(out[999], "line 1000");
    assert_eq!(out[1000], "last words");
    assert_eq!(exit, Exit::Signal(6), "SIGABRT");
}

#[test]
#[ignore = "needs root on Linux and ARCH_RUN_PROBE; see the file's header"]
fn an_oom_kill_spares_init_which_logs_signal_9() {
    let rig = Rig::new("oom");
    let (l, cg, log, host_if) =
        rig.start([0x73; 16], 4, 32 << 20, &["say", "before", "alloc", "256"]);
    assert!(l.init.wait_exit(30_000).unwrap());
    let kills = cg.oom_kills().unwrap();
    let (lines, exit, status) = finish(l, cg, &log, &host_if);
    assert!(kills >= 1, "oom_kill {kills}");
    assert_eq!(stdout(&lines), ["before"], "{status}");
    assert_eq!(
        exit,
        Exit::Signal(9),
        "init survived the group kill and logged the entry's end"
    );
}

#[test]
#[ignore = "needs root on Linux and ARCH_RUN_PROBE; see the file's header"]
fn stop_sends_sigterm_through_init() {
    let rig = Rig::new("stop");
    let (l, cg, log, host_if) =
        rig.start([0x74; 16], 5, 256 << 20, &["say", "up", "sleep", "60000"]);
    std::thread::sleep(Duration::from_millis(500));
    spawn::stop(&l.init, &cg, Duration::from_secs(10)).unwrap();
    let (lines, exit, status) = finish(l, cg, &log, &host_if);
    assert_eq!(stdout(&lines), ["up"], "{status}");
    assert_eq!(exit, Exit::Signal(15));
}

/// `arch-run record` end to end (decisions 99, 104, 105 and 110): a signed probe artifact, started through the same
/// start code `serve` uses, with the recording filter; the calls the probe made come back as names.
#[test]
#[ignore = "needs root on Linux and ARCH_RUN_PROBE; see the file's header"]
fn record_lists_the_calls_the_probe_makes() {
    use arch_artifact::manifest::{Manifest, Runtime};
    use arch_artifact::{build, keyfile, signed, store::Store};
    let probe =
        std::env::var("ARCH_RUN_PROBE").expect("set ARCH_RUN_PROBE to the static arch-run-probe");
    let dir = std::env::temp_dir().join(format!("arch-run-rec-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let files = dir.join("files");
    fs::create_dir_all(&files).unwrap();
    fs::copy(&probe, files.join("probe")).unwrap();
    fs::set_permissions(files.join("probe"), fs::Permissions::from_mode(0o555)).unwrap();
    // As in `Rig`: a binary every instance's user can reach.
    fs::copy(env!("CARGO_BIN_EXE_arch-run"), dir.join("arch-run")).unwrap();
    fs::set_permissions(dir.join("arch-run"), fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let top = Path::new("/sys/fs/cgroup");
    let enabled = fs::read_to_string(top.join("cgroup.subtree_control")).unwrap();
    if !enabled.split_whitespace().any(|c| c == "io") {
        fs::write(top.join("cgroup.subtree_control"), "+io").unwrap();
    }

    let key = keyfile::create(&dir.join("signing.key")).unwrap();
    fs::write(
        dir.join("trusted"),
        format!("{}\n", signed::hex(&key.public_key())),
    )
    .unwrap();
    let source = Store::open(&dir.join("source")).unwrap();
    let spec = Manifest {
        unit: "probe-unit".into(),
        release: "r1".into(),
        runtime: Runtime::StaticNative,
        entry: "probe".into(),
        args: ["say", "recorded", "exit", "0"]
            .map(str::to_string)
            .to_vec(),
        env: vec![],
        resources: Resources {
            cpu_weight: 100,
            cpu_quota_us: 0,
            cpu_period_us: 100_000,
            memory_max: 256 << 20,
            io_weight: 100,
            pids_max: 64,
        },
        ports: vec![],
        identity: "probe-unit.crossdock".into(),
        extra_syscalls: vec![],
        files: vec![],
    };
    let m = build::from_dir(&files, &source, spec).unwrap();
    let path = source.artifact_path("probe-unit", "r1");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, signed::seal(&m, &key).unwrap()).unwrap();

    let out = dir.join("recorded.list");
    let d = |p: &str| dir.join(p).to_string_lossy().into_owned();
    let run = std::process::Command::new(dir.join("arch-run"))
        .args([
            "record",
            "--trusted-keys",
            &d("trusted"),
            "--store",
            &d("store"),
            "--source",
            &d("source"),
        ])
        .args([
            "--state",
            &d("state"),
            "--instance-subnet",
            "10.251.1.0/30",
            "--first-uid",
            "3100000000",
        ])
        .args([
            "--unit",
            "probe-unit",
            "--release",
            "r1",
            "--out",
            &d("recorded.list"),
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let listed = fs::read_to_string(&out).unwrap_or_default();
    let _ = fs::remove_dir_all(&dir);
    assert!(run.status.success(), "{stdout}\n{stderr}");
    let names: Vec<&str> = listed.lines().filter(|l| !l.starts_with('#')).collect();
    // The probe prints a line and exits: at least write and exit_group, whatever else its start-up makes.
    for call in ["write", "exit_group"] {
        assert!(names.contains(&call), "{call} missing from {names:?}");
    }
    assert!(
        names.windows(2).all(|w| w[0] < w[1]),
        "sorted and de-duplicated"
    );
    assert!(
        stdout.contains("+ write"),
        "the empty checked-in list lacks it: {stdout}"
    );
    assert!(stdout.contains("entry exit: Code(0)"), "{stdout}");
    assert!(
        !Path::new("/sys/fs/cgroup/arch-run-record").exists(),
        "its cgroup is removed"
    );
}
