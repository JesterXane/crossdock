//! `arch-topology` (ARCH 9, JAM-676; wiki ARCH-Topology-Format): the topology manifest's command line.
//!
//! - `check <manifest> [--root <repo>]`: the manifest checks and the descriptor checks (decision 22).
//! - `plan <manifest> --unit <service or instance id>`: prints one process's plan (`plan/1`, or `plan/2` for a
//!   format 3 manifest).
//! - `up <manifest> [--root <repo>] [--configuration Debug|Release] [--timeout <seconds>] [-- <command>...]`: runs
//!   `check`, finds every unit's program from its host descriptor (decision 25), starts every unit and then
//!   `arch-router` on this machine, and waits until each is ready. Without a command it then waits for Ctrl+C (or for
//!   a unit to exit); with one, it runs the command once everything is ready and exits with its status. Either way it
//!   stops every process it started, also on Ctrl+C or SIGTERM while the units start or while the command runs.
//!
//! Exit codes: 0 success, 1 a check failed or a unit did not start, 2 usage or I/O. With a command, its own code.
#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arch_catalog_model::{Role, ServiceDescriptor};
use arch_fitness::discover::{Lang, Repo};
use arch_topology::Topology;

/// The environment variable that names the manifest a host reads its plan from.
pub const ENV_TOPOLOGY: &str = "CROSSDOCK_TOPOLOGY";
/// The environment variable that names a host's unit.
pub const ENV_UNIT: &str = "CROSSDOCK_UNIT";
/// The environment variable that gives `up`'s command the router's address.
pub const ENV_ROUTER: &str = "CROSSDOCK_ROUTER";

/// One process `up` starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// The unit's service, or `arch-router`.
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Where it listens.
    pub address: String,
    /// Whether readiness is `/health/ready` over h2c (units) or an accepted TCP connection (the router).
    pub http_ready: bool,
}

fn usage(err: &mut dyn Write) -> i32 {
    let _ = writeln!(
        err,
        "usage: arch-topology check <manifest> [--root <repo>]\n       arch-topology plan <manifest> --unit <service or instance id>\n       arch-topology up <manifest> [--root <repo>] [--configuration Debug|Release] [--timeout <seconds>] [-- <command>...]"
    );
    2
}

/// Runs the command line. `args` excludes the program name.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let Some((cmd, rest)) = args.split_first() else {
        return usage(err);
    };
    let (opts, command) = match rest.iter().position(|a| a == "--") {
        Some(i) => (&rest[..i], rest[i + 1..].to_vec()),
        None => (rest, Vec::new()),
    };
    let Some((manifest, flags)) = opts.split_first() else {
        return usage(err);
    };
    let mut root = PathBuf::from(".");
    let mut unit = None;
    let mut configuration = "Debug".to_string();
    let mut timeout = Duration::from_secs(60);
    let mut i = 0;
    while i < flags.len() {
        let value = flags.get(i + 1).cloned();
        match (flags[i].as_str(), value) {
            ("--root", Some(v)) => root = PathBuf::from(v),
            ("--unit", Some(v)) => unit = Some(v),
            ("--configuration", Some(v)) if v == "Debug" || v == "Release" => configuration = v,
            ("--timeout", Some(v)) => match v.parse::<u64>() {
                Ok(s) if (1..=3600).contains(&s) => timeout = Duration::from_secs(s),
                _ => return usage(err),
            },
            _ => return usage(err),
        }
        i += 2;
    }
    let manifest = PathBuf::from(manifest);
    let topology = match arch_topology::read(&manifest) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "{}:{e}", manifest.display());
            return if e.code == "io" { 2 } else { 1 };
        }
    };
    match cmd.as_str() {
        "plan" => {
            let Some(unit) = unit else {
                return usage(err);
            };
            match arch_topology::plan(&topology, &unit, &manifest_dir(&manifest)) {
                Ok(p) => {
                    let _ = out.write_all(p.as_bytes());
                    0
                }
                Err(e) => {
                    let _ = writeln!(err, "{}:{e}", manifest.display());
                    1
                }
            }
        }
        "check" if command.is_empty() && unit.is_none() => {
            let Some(repo) = load_repo(&root, err) else {
                return 2;
            };
            if report(&manifest, &topology, &repo, err) {
                let _ = writeln!(
                    out,
                    "{}: topology {} is valid: {} units",
                    manifest.display(),
                    topology.name,
                    topology.units.len()
                );
                0
            } else {
                1
            }
        }
        "up" if unit.is_none() => {
            let Some(repo) = load_repo(&root, err) else {
                return 2;
            };
            if !report(&manifest, &topology, &repo, err) {
                return 1;
            }
            let launches = match launches(&root, &topology, &repo, &configuration) {
                Ok(l) => l,
                Err(problems) => {
                    for p in problems {
                        let _ = writeln!(err, "{p}");
                    }
                    return 1;
                }
            };
            up(&manifest, &topology, &launches, timeout, &command, out, err)
        }
        _ => usage(err),
    }
}

/// The folder that holds the manifest, absolute.
fn manifest_dir(manifest: &Path) -> PathBuf {
    let abs = absolute(manifest);
    abs.parent().map(Path::to_path_buf).unwrap_or(abs)
}

/// `p` absolute, with `..` and symbolic links resolved when it exists (`std::fs::canonicalize`). On Windows that
/// gives a verbatim `\\?\` path, which .NET and the plan's data paths should not carry, so there it is only made
/// absolute (`std::path::absolute`).
fn absolute(p: &Path) -> PathBuf {
    let made = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    if cfg!(windows) {
        return made;
    }
    std::fs::canonicalize(p).unwrap_or(made)
}

fn load_repo(root: &Path, err: &mut dyn Write) -> Option<Repo> {
    if !root.join("Crossdock.slnx").is_file() && !root.join("arch").is_dir() {
        let _ = writeln!(
            err,
            "{} is not the repository root; pass --root <repo>",
            root.display()
        );
        return None;
    }
    let (repo, _findings) = arch_fitness::discover::load(root);
    Some(repo)
}

/// Runs the descriptor checks and prints every error. True when there were none.
fn report(manifest: &Path, t: &Topology, repo: &Repo, err: &mut dyn Write) -> bool {
    let descs: Vec<ServiceDescriptor> = repo.descriptors.iter().map(|d| d.desc.clone()).collect();
    let errors = arch_topology::check_descriptors(t, &descs);
    for e in &errors {
        let _ = writeln!(err, "{}:{e}", manifest.display());
    }
    errors.is_empty()
}

/// Every process `up` starts, in order: the registry's nodes (format 3), every unit's instances in the manifest's
/// order, then `arch-router`.
pub fn launches(
    root: &Path,
    t: &Topology,
    repo: &Repo,
    configuration: &str,
) -> Result<Vec<Launch>, Vec<String>> {
    let mut out = Vec::new();
    let mut problems = Vec::new();
    for (service, inst) in t.processes() {
        // A unit runs in the host that lists its service (decision 25). The registry is a Rust service that is its
        // own program: its own descriptor's `run` entry (ARCH 11).
        let runner = if service == arch_topology::REGISTRY_SERVICE {
            repo.descriptors
                .iter()
                .find(|d| d.desc.name.name == service && d.desc.service().is_some())
        } else {
            repo.descriptors.iter().find(|d| {
                matches!(&d.desc.role, Role::Host { services } if services.iter().any(|s| s.name == service))
            })
        };
        let Some(host) = runner else {
            problems.push(format!(
                "{service}: {}",
                if service == arch_topology::REGISTRY_SERVICE {
                    "no 'kind: service' descriptor is named registry"
                } else {
                    "no host lists it"
                }
            ));
            continue;
        };
        let Some(project) = repo.projects.iter().find(|p| p.dir == host.dir) else {
            problems.push(format!(
                "{service}: its host {} has no project next to {}",
                host.desc.name.name, host.file
            ));
            continue;
        };
        let stem = Path::new(&project.file)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let entry = host
            .desc
            .run
            .as_ref()
            .map(|r| r.entry.clone())
            .unwrap_or(stem);
        let program = match project.lang {
            Lang::CSharp => root
                .join(&host.dir)
                .join("bin")
                .join(configuration)
                .join("net10.0")
                .join(exe(&entry)),
            Lang::Rust => root
                .join("arch/target")
                .join(if configuration == "Release" {
                    "release"
                } else {
                    "debug"
                })
                .join(exe(&entry)),
        };
        if !program.is_file() {
            problems.push(format!(
                "{service}: its program {} is not built; build it first ({})",
                program.display(),
                match project.lang {
                    Lang::CSharp => format!("dotnet build -c {configuration}"),
                    Lang::Rust => "cargo build in arch/".to_string(),
                }
            ));
            continue;
        }
        out.push(Launch {
            name: if t.format == 1 {
                service.to_string()
            } else {
                inst.id.clone()
            },
            program,
            args: Vec::new(),
            address: inst.listen.clone(),
            http_ready: true,
        });
    }
    let router = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(exe("arch-router"))))
        .unwrap_or_else(|| PathBuf::from(exe("arch-router")));
    if router.is_file() {
        out.push(Launch {
            name: "arch-router".into(),
            program: router,
            args: Vec::new(),
            address: t.router.clone(),
            http_ready: false,
        });
    } else {
        problems.push(format!(
            "arch-router: {} is not built; run `cargo build -p arch-router` in arch/",
            router.display()
        ));
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

struct Running {
    launch: Launch,
    child: Child,
    log: PathBuf,
}

fn up(
    manifest: &Path,
    t: &Topology,
    launches: &[Launch],
    timeout: Duration,
    command: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let manifest_abs = absolute(manifest);
    let logs = manifest_dir(manifest).join("logs");
    if let Err(e) = fs::create_dir_all(&logs) {
        let _ = writeln!(err, "cannot create {}: {e}", logs.display());
        return 2;
    }
    let _ = writeln!(
        out,
        "topology {} ({}): {} processes and arch-router; logs in {}",
        t.name,
        manifest.display(),
        t.processes().len(),
        logs.display()
    );
    let mut running: Vec<Running> = Vec::new();
    let mut code = 0;
    for l in launches {
        // An instance id's ':' is not allowed in a Windows file name.
        let log = logs.join(format!("{}.log", l.name.replace(':', "_")));
        let started = (|| -> std::io::Result<Child> {
            let file = fs::File::create(&log)?;
            let file2 = file.try_clone()?;
            let mut cmd = Command::new(&l.program);
            cmd.args(&l.args)
                .env(ENV_TOPOLOGY, &manifest_abs)
                .stdin(Stdio::null())
                .stdout(file)
                .stderr(file2);
            if l.http_ready {
                cmd.env(ENV_UNIT, &l.name);
            }
            cmd.spawn()
        })();
        match started {
            Ok(child) => running.push(Running {
                launch: l.clone(),
                child,
                log,
            }),
            Err(e) => {
                let _ = writeln!(err, "{}: cannot start {}: {e}", l.name, l.program.display());
                code = 1;
                break;
            }
        }
    }
    // Watched once every unit is spawned and before the wait for readiness, so Ctrl+C or SIGTERM while the units
    // start, while they run, or while a `-- <command>` runs stops every process `up` started. Not before the units
    // are spawned: `install` blocks SIGINT and SIGTERM, and on Linux the .NET hosts spawned after it were measured to
    // start with both still blocked, so they ignored the SIGTERM that asks them to stop.
    let stop = match crossdb_sys::stop::install() {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(err, "cannot watch for Ctrl+C: {e}");
            stop_all(&mut running);
            return 2;
        }
    };
    if code == 0 {
        let _ = writeln!(
            out,
            "  {:<28} {:<22} {:>8}  ready",
            "unit", "address", "pid"
        );
        let deadline = Instant::now() + timeout;
        for r in &mut running {
            let began = Instant::now();
            match wait_ready(r, deadline, &stop) {
                Ok(()) => {
                    let _ = writeln!(
                        out,
                        "  {:<28} {:<22} {:>8}  {} ms",
                        r.launch.name,
                        r.launch.address,
                        r.child.id(),
                        began.elapsed().as_millis()
                    );
                }
                Err(Unready::Stopped) => {
                    let _ = writeln!(err, "stop requested while {} was starting", r.launch.name);
                    code = 1;
                    break;
                }
                Err(Unready::Failed(why)) => {
                    let _ = writeln!(
                        err,
                        "{}: {why}; its log {}:",
                        r.launch.name,
                        r.log.display()
                    );
                    let text = fs::read_to_string(&r.log).unwrap_or_default();
                    let lines: Vec<&str> = text.lines().collect();
                    for line in &lines[lines.len().saturating_sub(20)..] {
                        let _ = writeln!(err, "  | {line}");
                    }
                    code = 1;
                    break;
                }
            }
        }
    }
    if code == 0 {
        if command.is_empty() {
            let _ = writeln!(
                out,
                "all {} processes are ready; press Ctrl+C to stop them",
                running.len()
            );
            let _ = out.flush();
            code = wait_for_stop(&mut running, &stop, err);
        } else {
            let _ = writeln!(
                out,
                "all {} processes are ready; running: {}",
                running.len(),
                command.join(" ")
            );
            let _ = out.flush();
            code = match Command::new(&command[0])
                .args(&command[1..])
                .env(ENV_ROUTER, &t.router)
                .env(ENV_TOPOLOGY, &manifest_abs)
                .spawn()
            {
                Ok(child) => run_command(child, &stop, err),
                Err(e) => {
                    let _ = writeln!(err, "cannot run {}: {e}", command[0]);
                    2
                }
            };
        }
    }
    let n = running.len();
    stop_all(&mut running);
    let _ = writeln!(out, "stopped {n} processes");
    code
}

/// Waits until the unit answers `/health/ready` with 200 over h2c, or the router accepts a connection. Fails when
/// the process exits or `deadline` passes.
fn wait_ready(r: &mut Running, deadline: Instant, stop: &AtomicBool) -> Result<(), Unready> {
    let addr = resolve(&r.launch.address).map_err(Unready::Failed)?;
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err(Unready::Stopped);
        }
        if let Ok(Some(status)) = r.child.try_wait() {
            return Err(Unready::Failed(format!(
                "it exited with {status} before it was ready"
            )));
        }
        let ready = if r.launch.http_ready {
            probe(addr) == Some(200)
        } else {
            std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
        };
        if ready {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Unready::Failed(
                "it was not ready before the timeout".into(),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn resolve(address: &str) -> Result<std::net::SocketAddr, String> {
    use std::net::ToSocketAddrs;
    address
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.next())
        .ok_or_else(|| format!("cannot resolve {address}"))
}

/// `GET /health/ready` over HTTP/2 with prior knowledge: the response's status, or `None` if there was none.
pub fn probe(addr: std::net::SocketAddr) -> Option<u16> {
    use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};
    let config = RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    };
    RealRuntime::block_on(config, move |rt| async move {
        let work = async {
            let client =
                arch_http::h2::client::Client::connect(&rt, addr, arch_http::Limits::default())
                    .await
                    .ok()?;
            let req = arch_http::Request {
                method: "GET".into(),
                path: "/health/ready".into(),
                query: None,
                authority: Some(addr.to_string()),
                version: arch_http::Version::Http2,
                headers: arch_http::Headers::new(),
                body: arch_http::Body::empty(),
            };
            client.send(req).await.ok().map(|r| r.status)
        };
        match arch_http::local::race(work, rt.sleep(Duration::from_secs(2))).await {
            arch_http::local::Either::Left(s) => s,
            arch_http::local::Either::Right(()) => None,
        }
    })
    .ok()
    .flatten()
}

/// Why a unit did not become ready.
enum Unready {
    /// Ctrl+C or SIGTERM arrived first.
    Stopped,
    /// The process exited, its address did not resolve, or the timeout passed.
    Failed(String),
}

/// Runs `-- <command>` to its end: its exit code, or 1 if it ended on a signal. On Ctrl+C or SIGTERM, the command
/// is asked to stop as the units are, and `up` then stops the units.
fn run_command(mut child: Child, stop: &AtomicBool, err: &mut dyn Write) -> i32 {
    let mut asked = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.code().unwrap_or(1),
            Ok(None) => {}
            Err(e) => {
                let _ = writeln!(err, "cannot wait for the command: {e}");
                let _ = child.kill();
                let _ = child.wait();
                return 2;
            }
        }
        if !asked && stop.load(Ordering::SeqCst) {
            let _ = writeln!(err, "stop requested; stopping the command");
            ask_to_stop(&mut child);
            asked = true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits for Ctrl+C or SIGTERM, or for a process to exit. 0 on a stop request, 1 if a process exited.
fn wait_for_stop(running: &mut [Running], stop: &AtomicBool, err: &mut dyn Write) -> i32 {
    loop {
        if stop.load(Ordering::SeqCst) {
            return 0;
        }
        for r in running.iter_mut() {
            if let Ok(Some(status)) = r.child.try_wait() {
                let _ = writeln!(
                    err,
                    "{} exited with {status}; stopping the others",
                    r.launch.name
                );
                return 1;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Asks every process to stop (SIGTERM on Linux), waits up to 10 s, then kills what is left. In reverse order, so
/// the router stops first.
fn stop_all(running: &mut [Running]) {
    for r in running.iter_mut().rev() {
        if matches!(r.child.try_wait(), Ok(Some(_))) {
            continue;
        }
        ask_to_stop(&mut r.child);
    }
    wait_stopped(running);
}

/// SIGTERM on Linux (the hosts and the router stop gracefully on it), a kill elsewhere.
fn ask_to_stop(child: &mut Child) {
    #[cfg(target_os = "linux")]
    {
        let pid = i32::try_from(child.id()).unwrap_or(0);
        if pid <= 0 || crossdb_sys::isolation::kill(pid, crossdb_sys::isolation::SIGTERM).is_err() {
            let _ = child.kill();
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = child.kill();
    }
}

/// Waits up to 10 s for every process to exit, then kills what is left.
fn wait_stopped(running: &mut [Running]) {
    let deadline = Instant::now() + Duration::from_secs(10);
    for r in running.iter_mut().rev() {
        loop {
            match r.child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = r.child.kill();
                    let _ = r.child.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }
}
