//! `arch-run serve`: the runner daemon (JAM-727 decisions 13, 42, 46 to 48, 59, 70 to 72, 76, 77, 80 to 83, 88 and
//! 101 to 108). Linux only.
//!
//! **At start** it checks every flag and the machine, and refuses to run if any check fails: it runs as root; the
//! store and state directories are on one file system (decision 72); the secrets directory is a tmpfs (decision 77);
//! it takes over the instances' delegated cgroup, `--instances-cgroup` (decisions 59 and 134 to 136); the kernel applies `io.weight` for the disks it writes to
//! (decision 88). Then it reattaches to the instances its state files name (wiki ARCH-Run-State-Format, "Reattaching
//! at start") and listens on its Unix socket, mode 0600, accepting only callers whose `SO_PEERCRED` uid is 0
//! (decision 18).
//!
//! **The loop** (decision 101): one thread owns every instance and polls the listening socket, each client
//! connection, each running init's pidfd and a wake pipe. Opening an artifact, filling the store, building the root
//! and launching run on a small worker pool, which sends results back over a channel and writes a byte on the wake
//! pipe. A stop's grace and the wait after killing every process but init are timers in the loop. A second thread
//! waits for SIGTERM and SIGINT, which are blocked everywhere else; on either, the runner finishes the work in flight,
//! writes its metrics and exits, leaving the instances running in their own unit (decisions 70 and 134 to 136).
//!
//! **A run's end:** when init's pidfd becomes readable the runner reaps it, reads what init wrote on its status pipe,
//! takes the exit from the run log's `exit` record (decision 80), reports a rise in `memory.events`' `oom_kill` as
//! `oom-killed`, then `exited`, and deletes the run's root and host link (decision 72). The cgroup stays until
//! `remove`, so its counters cover every run of the instance.

use crate::api::{
    self, Event, EventKind, Exit, InstanceId, Message, Reply, Request, Secret, Side, State,
    StatusEntry, Volume,
};
use crate::cgroup::{Cgroup, Tree};
use crate::flags::{Flags, Times};
use crate::metrics::{self, Metrics};
use crate::runlog::{self, Body};
use crate::secrets;
use crate::slots::{Plan, Slots, Subnet};
use crate::spawn::{self, EntryStart, Launched};
use crate::start::{self, Filter, Node, StartError, Started};
use crate::state::{self, InstanceState, Settled, id_hex};
use crate::{iosupport, root};
use arch_artifact::keyfile;
use arch_artifact::store::Store;
use crossdb_sys::isolation::{
    self as iso, Child, POLL_ERR, POLL_HUP, POLL_IN, POLL_NVAL, POLL_OUT, PollEntry,
};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The flags `serve` takes (decision 42).
pub const FLAGS: &[(&str, Times)] = &[
    ("trusted-keys", Times::Once),
    ("store", Times::Once),
    ("source", Times::Once),
    ("state", Times::Once),
    ("instance-subnet", Times::Once),
    ("first-uid", Times::Once),
    ("max-instances", Times::Once),
    ("socket", Times::Once),
    ("log-max-bytes", Times::Once),
    ("instances-cgroup", Times::Once),
];

/// How many worker threads run starts and kills.
pub const WORKERS: usize = 4;
/// How long a start may take from launch to "entry started" before the runner gives up on it and kills the instance.
pub const START_LIMIT: Duration = Duration::from_secs(60);
/// A watching client that falls this far behind is disconnected; it reconnects and is told about the `gap`.
pub const MAX_OUTPUT: usize = 16 << 20;
/// Where the delegated cgroup hierarchy is mounted.
pub const CGROUP_MOUNT: &str = "/sys/fs/cgroup";

/// `serve`'s settings, every one checked before the runner starts.
#[derive(Debug)]
pub struct Config {
    pub trusted_keys: PathBuf,
    pub store: PathBuf,
    pub source: PathBuf,
    pub state: PathBuf,
    pub plan: Plan,
    pub socket: PathBuf,
    pub log_max_bytes: u64,
    /// The cgroup systemd delegates to `arch-run-instances.service` (decisions 134 to 136).
    pub instances_cgroup: PathBuf,
}

fn absolute(f: &Flags, name: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(f.required(name)?);
    if !p.is_absolute() {
        return Err(format!("--{name} must be an absolute path"));
    }
    Ok(p)
}

fn required_number<T: std::str::FromStr>(f: &Flags, name: &str) -> Result<T, String> {
    let v = f.required(name)?;
    v.parse()
        .map_err(|_| format!("--{name} {v:?} is not a number in range"))
}

/// Reads and checks the flags.
pub fn config(args: &[String]) -> Result<Config, String> {
    let f = Flags::parse(args, FLAGS)?;
    let subnet = Subnet::parse(f.required("instance-subnet")?)?;
    let plan = Plan::new(
        required_number(&f, "first-uid")?,
        subnet,
        required_number(&f, "max-instances")?,
    )?;
    let log_max_bytes = f.number("log-max-bytes", runlog::DEFAULT_MAX_BYTES)?;
    if log_max_bytes < runlog::MIN_MAX_BYTES {
        return Err(format!(
            "--log-max-bytes must be at least {}",
            runlog::MIN_MAX_BYTES
        ));
    }
    Ok(Config {
        trusted_keys: absolute(&f, "trusted-keys")?,
        store: absolute(&f, "store")?,
        source: absolute(&f, "source")?,
        state: absolute(&f, "state")?,
        plan,
        socket: absolute(&f, "socket")?,
        log_max_bytes,
        instances_cgroup: instances_cgroup(&f)?,
    })
}

/// `--instances-cgroup`: a directory under the cgroup mount, with no `..` (decision 134).
fn instances_cgroup(f: &Flags) -> Result<PathBuf, String> {
    let p = absolute(f, "instances-cgroup")?;
    let under = p
        .strip_prefix(CGROUP_MOUNT)
        .is_ok_and(|rel| !rel.as_os_str().is_empty());
    if !under || p.components().any(|c| c == std::path::Component::ParentDir) {
        return Err(format!(
            "--instances-cgroup {} must be a cgroup under {CGROUP_MOUNT}, such as \
             {CGROUP_MOUNT}/system.slice/arch-run-instances.service",
            p.display()
        ));
    }
    Ok(p)
}

/// Fits any text into the run API's argument text: printable ASCII, at most 1,024 bytes. Other bytes become `?`.
pub fn message(s: &str) -> String {
    s.chars()
        .map(|c| if (' '..='~').contains(&c) { c } else { '?' })
        .take(api::MAX_MESSAGE)
        .collect()
}

fn error_reply(code: &str, msg: &str) -> Message {
    Message::Reply(Reply::Error {
        code: code.to_string(),
        message: message(msg),
    })
}

/// The exit the run log's last `exit` record holds, or [`Exit::None`] if it has none or cannot be read.
pub fn logged_exit(path: &Path) -> Exit {
    match runlog::read_file(path) {
        Ok(Ok(log)) => log
            .records
            .iter()
            .rev()
            .find_map(|r| match r.body {
                Body::Exit(e) => Some(e),
                _ => None,
            })
            .unwrap_or(Exit::None),
        _ => Exit::None,
    }
}

/// The host pid of the process with pid `inner` in its own pid namespace, among `pids`: the last number of its
/// `NSpid` line in `/proc/<pid>/status` ([`man 5 proc`](https://man7.org/linux/man-pages/man5/proc.5.html),
/// `/proc/pid/status`).
fn with_inner_pid(proc_root: &Path, pids: &[u32], inner: u32) -> Option<u32> {
    pids.iter().copied().find(|p| {
        fs::read_to_string(proc_root.join(p.to_string()).join("status"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("NSpid:"))
                    .and_then(|v| v.split_ascii_whitespace().last()?.parse::<u32>().ok())
            })
            == Some(inner)
    })
}

/// After a runner restart: the entry's host pid. The entry is init's first fork, before init starts any thread, so it
/// is pid 2 in the instance's pid namespace; 0 once it has ended.
fn reattached_entry(init: u32) -> u32 {
    let proc_root = Path::new("/proc");
    let children =
        fs::read_to_string(format!("/proc/{init}/task/{init}/children")).unwrap_or_default();
    let pids: Vec<u32> = children
        .split_ascii_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect();
    with_inner_pid(proc_root, &pids, 2).unwrap_or(0)
}

/// Whether `/proc/<pid>/cgroup` names `dir` under the cgroup mount (reattach step 2).
fn in_cgroup(pid: u32, dir: &Path) -> bool {
    let Ok(rel) = dir.strip_prefix(CGROUP_MOUNT) else {
        return false;
    };
    let want = format!("0::/{}", rel.display());
    fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .map(|s| s.lines().any(|l| l == want))
        .unwrap_or(false)
}

// ---- the instances ----

/// What a running instance's init is: started by this runner (with its status pipe) or found at a restart.
#[derive(Debug)]
enum Proc {
    Launched(Launched),
    Reattached(Child),
}

impl Proc {
    fn init(&self) -> &Child {
        match self {
            Proc::Launched(l) => &l.init,
            Proc::Reattached(c) => c,
        }
    }
}

#[derive(Debug)]
struct Run {
    proc: Proc,
    cgroup: Cgroup,
}

/// Where a stop is (decision 82).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// SIGTERM sent; at the deadline every process but init is killed.
    Term,
    /// A worker is killing every process but init.
    Killing,
    /// Every process but init was killed; at the deadline the whole cgroup is killed.
    KilledButInit,
    /// `cgroup.kill` written; waiting for init's pidfd.
    CgroupKilled,
}

#[derive(Debug)]
struct Stop {
    phase: Phase,
    deadline: Instant,
}

/// A client waiting for an instance: `Started` gets `started` or an error when a start ends; `Stopped` gets `ok`
/// when the run ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    Started,
    Stopped,
}

/// What follows the current start or run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Then {
    Nothing,
    /// A stop asked for while starting, with its grace.
    Stop(u32),
    /// A restart: start again when the run ends.
    Restart,
}

#[derive(Debug)]
struct Instance {
    st: InstanceState,
    /// The entry's host pid while it runs, else 0.
    entry_pid: u32,
    run: Option<Run>,
    stop: Option<Stop>,
    waiters: Vec<(u64, Wait)>,
    then: Then,
    /// Whether a state file exists. A first start that fails is forgotten (decision 108).
    saved: bool,
    /// When the start in flight was asked for, for the start latency metric.
    asked: Option<Instant>,
    /// The start in flight is a restart.
    restarting: bool,
}

impl Instance {
    fn status(&self) -> StatusEntry {
        let (memory_current, cpu_usage_us) = self
            .run
            .as_ref()
            .map(|r| {
                (
                    r.cgroup.memory_current().unwrap_or(0),
                    r.cgroup.cpu_usage_us().unwrap_or(0),
                )
            })
            .unwrap_or((0, 0));
        StatusEntry {
            id: self.st.id,
            unit: self.st.unit.clone(),
            release: self.st.release.clone(),
            state: self.st.state,
            pid: self.entry_pid,
            exit: self.st.exit,
            restarts: self.st.restarts,
            oom_kills: self.st.oom_kills,
            memory_current,
            cpu_usage_us,
        }
    }
}

// ---- the worker pool ----

#[derive(Debug)]
struct StartJob {
    id: InstanceId,
    unit: String,
    release: String,
    volumes: Vec<Volume>,
    secrets: Vec<Secret>,
    start: u32,
    slot: u32,
    uid_base: u32,
    address: [u8; 4],
}

#[derive(Debug)]
enum Job {
    Start(StartJob),
    KillButInit { id: InstanceId, init: u32 },
}

#[derive(Debug)]
enum Done {
    Start {
        id: InstanceId,
        result: Result<Box<(Started, u32)>, StartError>,
    },
    Killed {
        id: InstanceId,
        result: io::Result<()>,
    },
}

fn run_start(node: &Node, j: &StartJob) -> Result<(Started, u32), StartError> {
    let m = start::open_artifact(node, &j.unit, &j.release)?;
    let mut s = start::start(
        node,
        &start::Request {
            id: j.id,
            unit: &j.unit,
            release: &j.release,
            volumes: &j.volumes,
            secrets: &j.secrets,
            start: j.start,
            slot: j.slot,
            uid_base: j.uid_base,
            address: j.address,
            filter: Filter::Enforce,
        },
        m,
    )?;
    let fail = |s: Started, why: String| {
        let _ = s.launched.init.wait();
        let _ = start::clean_up_run(&node.state, &j.id, j.slot);
        Err(StartError::new("start-failed", why))
    };
    match s.launched.await_entry(START_LIMIT) {
        Ok(EntryStart::Running(pid)) => Ok((s, pid)),
        Ok(EntryStart::Failed(records)) => {
            let why: Vec<String> = records
                .iter()
                .filter_map(|r| match r {
                    crate::handoff::Status::SetupFailed(t) => Some(t.clone()),
                    _ => None,
                })
                .collect();
            let why = if why.is_empty() {
                "init ended before it started the entry".to_string()
            } else {
                why.join("; ")
            };
            fail(s, why)
        }
        Err(e) => {
            let _ = s.cgroup.kill();
            fail(s, format!("init did not start the entry: {e}"))
        }
    }
}

fn worker(
    node: Arc<Node>,
    jobs: Arc<Mutex<Receiver<Job>>>,
    done: Sender<Done>,
    wake: Arc<Mutex<PipeWriter>>,
) {
    loop {
        let job = match jobs.lock().unwrap_or_else(|p| p.into_inner()).recv() {
            Ok(j) => j,
            Err(_) => return,
        };
        let d = match job {
            Job::Start(j) => Done::Start {
                id: j.id,
                result: run_start(&node, &j).map(Box::new),
            },
            Job::KillButInit { id, init } => Done::Killed {
                id,
                result: match node.tree.open(&id) {
                    Some(cg) => spawn::kill_all_but_init(init, &cg),
                    None => Err(io::Error::other("the instance's cgroup is gone")),
                },
            },
        };
        if done.send(d).is_err() {
            return;
        }
        let _ = wake
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .write_all(b"w");
    }
}

// ---- client connections ----

#[derive(Debug)]
struct Conn {
    stream: UnixStream,
    inb: Vec<u8>,
    out: Vec<u8>,
    watching: bool,
    /// Close once `out` is written (after a decoding error).
    closing: bool,
    dead: bool,
}

/// Splits whole frames off the front of `inb`: each body, or the decoding error that closes the connection.
fn frames(inb: &mut Vec<u8>) -> Vec<Result<Vec<u8>, api::Error>> {
    let mut out = Vec::new();
    loop {
        if inb.len() < 4 {
            return out;
        }
        let n = u32::from_le_bytes(inb[..4].try_into().unwrap()) as usize;
        if !(api::MIN_BODY..=api::MAX_BODY).contains(&n) {
            inb.clear();
            out.push(Err(api::Error::BadFrame(format!(
                "length {n} is outside {} to {}",
                api::MIN_BODY,
                api::MAX_BODY
            ))));
            return out;
        }
        if inb.len() < 4 + n {
            return out;
        }
        let body = inb[4..4 + n].to_vec();
        inb.drain(..4 + n);
        out.push(Ok(body));
    }
}

// ---- the daemon ----

struct Daemon {
    node: Arc<Node>,
    plan: Plan,
    slots: Slots,
    dir: state::Dir,
    secrets: secrets::Store,
    instances: BTreeMap<InstanceId, Instance>,
    conns: BTreeMap<u64, Conn>,
    next_conn: u64,
    events: VecDeque<Event>,
    seq: u64,
    metrics: Metrics,
    listener: UnixListener,
    jobs: Sender<Job>,
    done: Receiver<Done>,
    wake: PipeReader,
    in_flight: usize,
}

/// What a poll entry belongs to.
#[derive(Clone, Copy, Debug)]
enum Tag {
    Listener,
    Wake,
    Conn(u64),
    Init(InstanceId),
}

/// Runs `serve` until SIGTERM or SIGINT.
pub fn run(args: &[String]) -> Result<(), String> {
    let cfg = config(args)?;
    // Blocked before any thread starts, so every thread inherits the mask and only the signal thread takes them.
    iso::block_signals(&[iso::SIGTERM, iso::SIGINT]).map_err(|e| format!("block signals: {e}"))?;
    let mut d = Daemon::open(&cfg)?;
    eprintln!(
        "arch-run serve: listening on {} with {} instances",
        cfg.socket.display(),
        d.instances.len()
    );
    d.serve();
    let _ = fs::remove_file(&cfg.socket);
    Ok(())
}

/// The modes of the state directory and its parts (decision 133). Init runs as the instance's unprivileged host uid and
/// must pass through `<state>/roots/` to mount its own root, so those two are traverse-only (0711: no listing); the
/// state files and run logs are root's alone.
pub const STATE_MODES: [(&str, u32); 4] = [
    ("", 0o711),
    ("roots", 0o711),
    ("instances", 0o700),
    ("logs", 0o700),
];

/// Makes the state directory's parts and sets their modes (decision 133).
pub fn prepare_state(state: &Path) -> io::Result<()> {
    for (sub, mode) in STATE_MODES {
        let dir = state.join(sub);
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn check(what: &str, r: io::Result<()>) -> Result<(), String> {
    r.map_err(|e| format!("{what}: {e}"))
}

impl Daemon {
    fn open(cfg: &Config) -> Result<Daemon, String> {
        let me = fs::metadata("/proc/self").map_err(|e| format!("/proc/self: {e}"))?;
        if me.uid() != 0 {
            return Err("arch-run serve must run as root (decision 13)".into());
        }
        let trusted = keyfile::read_trusted(&cfg.trusted_keys).map_err(|e| e.to_string())?;
        let store = Store::open(&cfg.store).map_err(|e| format!("--store: {e}"))?;
        let source = Store::open(&cfg.source).map_err(|e| format!("--source: {e}"))?;
        check("--state", prepare_state(&cfg.state))?;
        if !root::same_file_system(&cfg.store, &cfg.state).map_err(|e| e.to_string())? {
            return Err(format!(
                "--store {} and --state {} are on different file systems: roots are built from hard links to the \
                 store (decision 72)",
                cfg.store.display(),
                cfg.state.display()
            ));
        }
        let secrets = secrets::Store::open(Path::new(secrets::DEFAULT_DIR))
            .map_err(|e| format!("{}: {e}", secrets::DEFAULT_DIR))?;
        secrets.check_memory_only().map_err(|e| e.to_string())?;
        let tree = Tree::adopt_at(cfg.instances_cgroup.clone()).map_err(|e| {
            format!(
                "--instances-cgroup: take over the cgroup of arch-run-instances.service (Delegate=yes and \
                 DelegateSubgroup=hold, decisions 59 and 134 to 136): {e}"
            )
        })?;
        let devices = iosupport::devices_of(&[&cfg.store, &cfg.state])?;
        iosupport::check_tree(&iosupport::Roots::default(), &tree, &devices)?;
        let host = fs::read_to_string("/proc/sys/kernel/hostname")
            .map_err(|e| format!("/proc/sys/kernel/hostname: {e}"))?
            .trim()
            .to_string();
        let node = Arc::new(Node {
            exe: PathBuf::from("/proc/self/exe"),
            store,
            source,
            trusted,
            state: cfg.state.clone(),
            tree,
            log_max_bytes: cfg.log_max_bytes,
            node: host,
        });
        let dir = state::Dir::open(&cfg.state.join("instances"))
            .map_err(|e| format!("state directory: {e}"))?;
        let listener = bind(&cfg.socket)?;
        let (jobs, job_rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let (wake, wake_w) = io::pipe().map_err(|e| format!("wake pipe: {e}"))?;
        let wake_w = Arc::new(Mutex::new(wake_w));
        let job_rx = Arc::new(Mutex::new(job_rx));
        for _ in 0..WORKERS {
            let (n, j, t, w) = (
                Arc::clone(&node),
                Arc::clone(&job_rx),
                done_tx.clone(),
                Arc::clone(&wake_w),
            );
            std::thread::spawn(move || worker(n, j, t, w));
        }
        let w = Arc::clone(&wake_w);
        std::thread::spawn(move || {
            while iso::wait_signal(&[iso::SIGTERM, iso::SIGINT]).is_err() {}
            SHUTDOWN.store(true, Ordering::SeqCst);
            let _ = w.lock().unwrap_or_else(|p| p.into_inner()).write_all(b"s");
        });
        let mut d = Daemon {
            node,
            plan: cfg.plan,
            slots: Slots::default(),
            dir,
            secrets,
            instances: BTreeMap::new(),
            conns: BTreeMap::new(),
            next_conn: 1,
            events: VecDeque::new(),
            seq: 0,
            metrics: Metrics::default(),
            listener,
            jobs,
            done,
            wake,
            in_flight: 0,
        };
        d.reattach()?;
        Ok(d)
    }

    /// Wiki ARCH-Run-State-Format, "Reattaching at start".
    fn reattach(&mut self) -> Result<(), String> {
        let (found, broken) = self
            .dir
            .load()
            .map_err(|e| format!("read the state files: {e}"))?;
        for b in broken {
            eprintln!(
                "arch-run serve: {} does not read ({}); moved to {}",
                b.file.display(),
                b.error,
                b.moved_to.display()
            );
        }
        for mut st in found {
            state::check_slot(&st, &self.plan)?;
            self.slots.hold(st.slot);
            let id = st.id;
            let cgroup = self.node.tree.open(&id);
            let mut run = None;
            if st.state != State::Exited {
                let child = Child::open(st.init_pid as i32).ok();
                let alive = match (&child, &cgroup) {
                    (Some(c), Some(cg)) => {
                        !c.wait_exit(0).unwrap_or(true) && in_cgroup(st.init_pid, cg.dir())
                    }
                    _ => false,
                };
                let log = spawn::log_path(&self.node.state, &id, st.start);
                match state::settle(&mut st, alive, logged_exit(&log)) {
                    Settled::Alive => {
                        run = Some(Run {
                            proc: Proc::Reattached(child.expect("alive implies a pidfd")),
                            cgroup: self.node.tree.open(&id).expect("alive implies a cgroup"),
                        });
                    }
                    Settled::EndedWhileDown => {
                        self.dir
                            .save(&st)
                            .map_err(|e| format!("save {}: {e}", id_hex(&id)))?;
                        let _ = start::clean_up_run(&self.node.state, &id, st.slot);
                        self.event(id, EventKind::Exited(st.exit));
                    }
                    Settled::Idle => {}
                }
            }
            let entry_pid = run
                .as_ref()
                .map(|r: &Run| reattached_entry(r.proc.init().pid() as u32))
                .unwrap_or(0);
            let stopping = st.state == State::Stopping;
            self.instances.insert(
                id,
                Instance {
                    st,
                    entry_pid,
                    run,
                    stop: None,
                    waiters: Vec::new(),
                    then: Then::Nothing,
                    saved: true,
                    asked: None,
                    restarting: false,
                },
            );
            // A stop in progress when the runner went down goes on at once: its grace is gone with the runner.
            if stopping && self.instances[&id].run.is_some() {
                self.begin_stop(id, 0);
            }
        }
        Ok(())
    }

    fn serve(&mut self) {
        let mut next_tick = Instant::now();
        loop {
            let now = Instant::now();
            if now >= next_tick {
                self.tick();
                next_tick = now + metrics::INTERVAL;
            }
            self.timers(now);
            if SHUTDOWN.load(Ordering::SeqCst) && self.in_flight == 0 {
                self.tick();
                return;
            }
            let deadline = self
                .instances
                .values()
                .filter_map(|i| i.stop.as_ref().map(|s| s.deadline))
                .fold(next_tick, Instant::min);
            let timeout = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(60_000) as i32;
            let (mut fds, tags) = self.poll_set();
            if iso::poll(&mut fds, timeout).is_err() {
                continue;
            }
            for (f, tag) in fds.iter().zip(tags) {
                if f.revents == 0 {
                    continue;
                }
                match tag {
                    Tag::Listener => self.accept(),
                    Tag::Wake => self.drain_wake(),
                    Tag::Conn(c) => self.conn_ready(c, f.revents),
                    Tag::Init(id) => self.run_ended(id),
                }
            }
            self.flush_all();
        }
    }

    fn poll_set(&self) -> (Vec<PollEntry>, Vec<Tag>) {
        let mut fds = Vec::new();
        let mut tags = Vec::new();
        let mut add = |fd: i32, events: i16, tag: Tag| {
            fds.push(PollEntry {
                fd,
                events,
                revents: 0,
            });
            tags.push(tag);
        };
        if !SHUTDOWN.load(Ordering::SeqCst) {
            add(self.listener.as_raw_fd(), POLL_IN, Tag::Listener);
        }
        add(self.wake.as_raw_fd(), POLL_IN, Tag::Wake);
        for (&c, conn) in &self.conns {
            let events = if conn.out.is_empty() {
                POLL_IN
            } else {
                POLL_IN | POLL_OUT
            };
            add(conn.stream.as_raw_fd(), events, Tag::Conn(c));
        }
        for (id, i) in &self.instances {
            if let Some(r) = &i.run {
                add(r.proc.init().pidfd().as_raw_fd(), POLL_IN, Tag::Init(*id));
            }
        }
        (fds, tags)
    }

    // ---- events and replies ----

    fn event(&mut self, id: InstanceId, kind: EventKind) {
        self.seq += 1;
        let e = Event {
            seq: self.seq,
            id,
            kind,
        };
        if self.events.len() == api::EVENT_RING {
            self.events.pop_front();
        }
        self.events.push_back(e.clone());
        let m = Message::Event(e);
        let watchers: Vec<u64> = self
            .conns
            .iter()
            .filter(|(_, c)| c.watching)
            .map(|(&k, _)| k)
            .collect();
        for c in watchers {
            self.send(c, &m);
        }
    }

    fn send(&mut self, c: u64, m: &Message) {
        let Some(conn) = self.conns.get_mut(&c) else {
            return;
        };
        match api::encode(m) {
            Ok(frame) => {
                if conn.out.len() + frame.len() > MAX_OUTPUT {
                    conn.dead = true;
                } else {
                    conn.out.extend_from_slice(&frame);
                }
            }
            // The runner built a message its own format refuses: a bug. Say so rather than send bytes no reader takes.
            Err(e) => eprintln!("arch-run serve: cannot encode a reply: {e}"),
        }
    }

    fn started_reply(i: &Instance) -> Message {
        Message::Reply(Reply::Started {
            id: i.st.id,
            pid: i.entry_pid,
            first_uid: i.st.uid_base,
            address: i.st.address,
        })
    }

    /// Answers every waiter of `id` waiting for `which` with `m`.
    fn answer(&mut self, id: InstanceId, which: Wait, m: &Message) {
        let Some(i) = self.instances.get_mut(&id) else {
            return;
        };
        let (now, keep): (Vec<_>, Vec<_>) = i.waiters.drain(..).partition(|(_, w)| *w == which);
        i.waiters = keep;
        for (c, _) in now {
            self.send(c, m);
        }
    }

    // ---- connections ----

    fn accept(&mut self) {
        loop {
            let stream = match self.listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(_) => return,
            };
            // Decision 18: only root may use the API; anyone else is closed without a word.
            if iso::peer_uid(stream.as_fd()).ok() != Some(0)
                || stream.set_nonblocking(true).is_err()
            {
                continue;
            }
            let c = self.next_conn;
            self.next_conn += 1;
            self.conns.insert(
                c,
                Conn {
                    stream,
                    inb: Vec::new(),
                    out: Vec::new(),
                    watching: false,
                    closing: false,
                    dead: false,
                },
            );
        }
    }

    fn conn_ready(&mut self, c: u64, revents: i16) {
        if revents & POLL_NVAL != 0 {
            self.conns.remove(&c);
            return;
        }
        if revents & (POLL_IN | POLL_HUP | POLL_ERR) != 0 {
            let mut buf = [0u8; 65_536];
            loop {
                let Some(conn) = self.conns.get_mut(&c) else {
                    return;
                };
                match conn.stream.read(&mut buf) {
                    Ok(0) => {
                        conn.dead = true;
                        break;
                    }
                    Ok(n) => {
                        if conn.watching || conn.closing {
                            continue;
                        }
                        conn.inb.extend_from_slice(&buf[..n]);
                        if conn.inb.len() > api::MAX_BODY + 4 {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        conn.dead = true;
                        break;
                    }
                }
            }
            let bodies = match self.conns.get_mut(&c) {
                Some(conn) if !conn.closing => frames(&mut conn.inb),
                _ => Vec::new(),
            };
            for b in bodies {
                let decoded = b.and_then(|b| api::decode(&b, Some(Side::Client)));
                match decoded {
                    Ok(Message::Request(r)) => self.request(c, r),
                    Ok(_) => unreachable!("a client frame decodes only to a request"),
                    Err(e) => {
                        self.send(c, &error_reply(e.code(), &e.to_string()));
                        if let Some(conn) = self.conns.get_mut(&c) {
                            conn.closing = true;
                        }
                        break;
                    }
                }
                if self.conns.get(&c).is_none_or(|k| k.watching) {
                    break;
                }
            }
        }
    }

    fn flush_all(&mut self) {
        let mut gone = Vec::new();
        for (&c, conn) in self.conns.iter_mut() {
            while !conn.out.is_empty() && !conn.dead {
                match conn.stream.write(&conn.out) {
                    Ok(0) => conn.dead = true,
                    Ok(n) => {
                        conn.out.drain(..n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => conn.dead = true,
                }
            }
            if conn.dead || (conn.closing && conn.out.is_empty()) {
                gone.push(c);
            }
        }
        for c in gone {
            self.conns.remove(&c);
            for i in self.instances.values_mut() {
                i.waiters.retain(|(w, _)| *w != c);
            }
        }
    }

    // ---- requests ----

    fn request(&mut self, c: u64, r: Request) {
        match r {
            Request::Start {
                id,
                unit,
                release,
                volumes,
                secrets,
            } => self.start(c, id, unit, release, volumes, secrets),
            Request::Stop { id, grace_ms } => self.stop(c, id, grace_ms),
            Request::Restart { id, grace_ms } => self.restart(c, id, grace_ms),
            Request::Status(which) => {
                let entries: Vec<StatusEntry> = match which {
                    None => self.instances.values().map(Instance::status).collect(),
                    Some(id) => match self.instances.get(&id) {
                        Some(i) => vec![i.status()],
                        None => return self.unknown(c, &id),
                    },
                };
                self.send(c, &Message::Reply(Reply::Status(entries)));
            }
            Request::Watch { after } => {
                if let Some(conn) = self.conns.get_mut(&c) {
                    conn.watching = true;
                    conn.inb.clear();
                }
                let oldest = self.events.front().map(|e| e.seq);
                if let Some(oldest) = oldest
                    && after != 0
                    && after + 1 < oldest
                {
                    self.send(c, &Message::Gap { oldest });
                }
                let held: Vec<Message> = self
                    .events
                    .iter()
                    .filter(|e| e.seq > after)
                    .cloned()
                    .map(Message::Event)
                    .collect();
                for m in held {
                    self.send(c, &m);
                }
            }
            Request::Remove { id } => self.remove(c, id),
        }
    }

    fn unknown(&mut self, c: u64, id: &InstanceId) {
        self.send(
            c,
            &error_reply("unknown-instance", &format!("no instance {}", id_hex(id))),
        );
    }

    fn start(
        &mut self,
        c: u64,
        id: InstanceId,
        unit: String,
        release: String,
        volumes: Vec<Volume>,
        secrets: Vec<Secret>,
    ) {
        if let Some(i) = self.instances.get_mut(&id) {
            if i.st.unit != unit || i.st.release != release {
                let m = format!(
                    "instance {} is unit {} release {}",
                    id_hex(&id),
                    i.st.unit,
                    i.st.release
                );
                return self.send(c, &error_reply("instance-exists", &m));
            }
            // A retried start (decision 47): the same answer, and nothing started again.
            if i.st.state == State::Starting {
                i.waiters.push((c, Wait::Started));
                return;
            }
            let m = Self::started_reply(i);
            return self.send(c, &m);
        }
        if SHUTDOWN.load(Ordering::SeqCst) {
            return self.send(
                c,
                &error_reply("start-failed", "the runner is shutting down"),
            );
        }
        let Some(slot) = self.slots.take(self.plan.max) else {
            self.metrics.failed("start-failed");
            let m = format!("every slot is in use (--max-instances {})", self.plan.max);
            return self.send(c, &error_reply("start-failed", &m));
        };
        if let Err(e) = self.secrets.save(&id, &secrets) {
            self.slots.release(slot);
            self.metrics.failed("start-failed");
            return self.send(c, &error_reply("start-failed", &format!("secrets: {e}")));
        }
        let st = InstanceState {
            id,
            unit: unit.clone(),
            release: release.clone(),
            slot,
            uid_base: self.plan.uid_base(slot),
            address: self.plan.address(slot),
            start: 1,
            restarts: 0,
            state: State::Starting,
            init_pid: 0,
            exit: Exit::None,
            oom_kills: 0,
            volumes: volumes.clone(),
        };
        let job = StartJob {
            id,
            unit,
            release,
            volumes,
            secrets,
            start: 1,
            slot: st.slot,
            uid_base: st.uid_base,
            address: st.address,
        };
        self.instances.insert(
            id,
            Instance {
                st,
                entry_pid: 0,
                run: None,
                stop: None,
                waiters: vec![(c, Wait::Started)],
                then: Then::Nothing,
                saved: false,
                asked: Some(Instant::now()),
                restarting: false,
            },
        );
        self.dispatch(Job::Start(job));
    }

    fn dispatch(&mut self, j: Job) {
        self.in_flight += 1;
        // The workers live as long as the daemon, so the channel is open.
        let _ = self.jobs.send(j);
    }

    /// Starts an existing instance again (restart), with the volumes it was started with and its kept secrets.
    fn start_again(&mut self, id: InstanceId) {
        let Some(i) = self.instances.get_mut(&id) else {
            return;
        };
        let secrets = match self.secrets.load(&id) {
            Ok(s) => s,
            Err(e) => {
                let e = StartError::new("start-failed", format!("secrets: {e}"));
                return self.start_finished(id, Err(e));
            }
        };
        i.st.state = State::Starting;
        i.st.start += 1;
        i.st.exit = Exit::None;
        i.asked = Some(Instant::now());
        i.restarting = true;
        let job = StartJob {
            id,
            unit: i.st.unit.clone(),
            release: i.st.release.clone(),
            volumes: i.st.volumes.clone(),
            secrets,
            start: i.st.start,
            slot: i.st.slot,
            uid_base: i.st.uid_base,
            address: i.st.address,
        };
        self.dispatch(Job::Start(job));
    }

    fn start_finished(&mut self, id: InstanceId, result: Result<Box<(Started, u32)>, StartError>) {
        let Some(i) = self.instances.get_mut(&id) else {
            return;
        };
        match result {
            Ok(started) => {
                let (s, entry_pid) = *started;
                if let Some(t) = i.asked.take() {
                    self.metrics.started(t.elapsed());
                }
                i.st.state = State::Running;
                i.st.init_pid = s.launched.init.pid() as u32;
                if i.restarting {
                    i.st.restarts += 1;
                    i.restarting = false;
                }
                i.entry_pid = entry_pid;
                i.run = Some(Run {
                    proc: Proc::Launched(s.launched),
                    cgroup: s.cgroup,
                });
                i.saved = true;
                if let Err(e) = self.dir.save(&i.st) {
                    eprintln!("arch-run serve: save {}: {e}", id_hex(&id));
                }
                let m = Self::started_reply(i);
                let then = std::mem::replace(&mut i.then, Then::Nothing);
                self.event(id, EventKind::Started { pid: entry_pid });
                self.answer(id, Wait::Started, &m);
                match then {
                    Then::Stop(grace) => self.begin_stop(id, grace),
                    // A restart asked for while starting: the start it waited for is this one.
                    Then::Restart | Then::Nothing => {}
                }
            }
            Err(e) => {
                self.metrics.failed(e.code);
                let msg = message(&e.message);
                self.event(
                    id,
                    EventKind::StartFailed {
                        code: e.code.to_string(),
                        message: msg.clone(),
                    },
                );
                self.answer(id, Wait::Started, &error_reply(e.code, &msg));
                let i = self.instances.get_mut(&id).expect("still here");
                if i.saved {
                    i.st.state = State::Exited;
                    i.st.init_pid = 0;
                    i.st.exit = Exit::None;
                    i.then = Then::Nothing;
                    i.restarting = false;
                    i.asked = None;
                    if let Err(e) = self.dir.save(&i.st) {
                        eprintln!("arch-run serve: save {}: {e}", id_hex(&id));
                    }
                    self.answer(id, Wait::Stopped, &Message::Reply(Reply::Ok(id)));
                } else {
                    // Decision 108: a first start that fails is forgotten.
                    self.answer(id, Wait::Stopped, &Message::Reply(Reply::Ok(id)));
                    self.forget(id);
                }
            }
        }
    }

    /// Releases everything an instance holds: cgroup, secrets, run logs, root, host link, state file and slot.
    fn forget(&mut self, id: InstanceId) {
        let Some(i) = self.instances.remove(&id) else {
            return;
        };
        let hex = id_hex(&id);
        let _ = start::clean_up_run(&self.node.state, &id, i.st.slot);
        if let Some(cg) = self.node.tree.open(&id)
            && let Err(e) = cg.remove()
        {
            eprintln!("arch-run serve: remove the cgroup of {hex}: {e}");
        }
        if let Err(e) = self.secrets.remove(&id) {
            eprintln!("arch-run serve: remove the secrets of {hex}: {e}");
        }
        let logs = self.node.state.join("logs").join(&hex);
        if let Err(e) = fs::remove_dir_all(&logs)
            && e.kind() != io::ErrorKind::NotFound
        {
            eprintln!("arch-run serve: remove {}: {e}", logs.display());
        }
        if let Err(e) = self.dir.delete(&id) {
            eprintln!("arch-run serve: delete the state file of {hex}: {e}");
        }
        self.slots.release(i.st.slot);
    }

    fn stop(&mut self, c: u64, id: InstanceId, grace_ms: u32) {
        let Some(i) = self.instances.get_mut(&id) else {
            return self.unknown(c, &id);
        };
        match i.st.state {
            State::Exited => self.send(c, &Message::Reply(Reply::Ok(id))),
            State::Starting => {
                i.waiters.push((c, Wait::Stopped));
                i.then = Then::Stop(grace_ms);
            }
            State::Stopping => {
                i.waiters.push((c, Wait::Stopped));
                // A restart under way becomes a plain stop.
                if i.then == Then::Restart {
                    i.then = Then::Nothing;
                }
            }
            State::Running => {
                i.waiters.push((c, Wait::Stopped));
                self.begin_stop(id, grace_ms);
            }
        }
    }

    fn restart(&mut self, c: u64, id: InstanceId, grace_ms: u32) {
        let Some(i) = self.instances.get_mut(&id) else {
            return self.unknown(c, &id);
        };
        i.waiters.push((c, Wait::Started));
        match i.st.state {
            State::Exited => self.start_again(id),
            // The start in flight answers it.
            State::Starting => {}
            State::Stopping => i.then = Then::Restart,
            State::Running => {
                i.then = Then::Restart;
                self.begin_stop(id, grace_ms);
            }
        }
    }

    fn remove(&mut self, c: u64, id: InstanceId) {
        let Some(i) = self.instances.get(&id) else {
            return self.unknown(c, &id);
        };
        if i.st.state != State::Exited {
            let m = format!("instance {} is {}", id_hex(&id), i.st.state.as_str());
            return self.send(c, &error_reply("still-running", &m));
        }
        self.forget(id);
        self.send(c, &Message::Reply(Reply::Ok(id)));
    }

    // ---- stopping ----

    /// SIGTERM to init, which forwards it to the entry (decisions 66 and 82); the grace starts now.
    fn begin_stop(&mut self, id: InstanceId, grace_ms: u32) {
        let Some(i) = self.instances.get_mut(&id) else {
            return;
        };
        let Some(run) = &i.run else {
            return;
        };
        let deadline = Instant::now() + Duration::from_millis(grace_ms as u64);
        if let Some(s) = &mut i.stop {
            // Already stopping: a shorter grace takes over.
            if s.phase == Phase::Term && deadline < s.deadline {
                s.deadline = deadline;
            }
            return;
        }
        let _ = run.proc.init().signal(iso::SIGTERM);
        i.stop = Some(Stop {
            phase: Phase::Term,
            deadline,
        });
        if i.st.state != State::Stopping {
            i.st.state = State::Stopping;
            if let Err(e) = self.dir.save(&i.st) {
                eprintln!("arch-run serve: save {}: {e}", id_hex(&id));
            }
        }
    }

    fn timers(&mut self, now: Instant) {
        let due: Vec<(InstanceId, Phase, u32)> = self
            .instances
            .iter()
            .filter_map(|(id, i)| {
                let s = i.stop.as_ref()?;
                let run = i.run.as_ref()?;
                (s.deadline <= now && s.phase != Phase::Killing && s.phase != Phase::CgroupKilled)
                    .then(|| (*id, s.phase, run.proc.init().pid() as u32))
            })
            .collect();
        for (id, phase, init) in due {
            let i = self.instances.get_mut(&id).expect("listed above");
            let s = i.stop.as_mut().expect("listed above");
            match phase {
                Phase::Term => {
                    s.phase = Phase::Killing;
                    self.dispatch(Job::KillButInit { id, init });
                }
                Phase::KilledButInit => {
                    s.phase = Phase::CgroupKilled;
                    if let Some(r) = &i.run
                        && let Err(e) = r.cgroup.kill()
                    {
                        eprintln!("arch-run serve: cgroup.kill for {}: {e}", id_hex(&id));
                    }
                }
                Phase::Killing | Phase::CgroupKilled => {}
            }
        }
    }

    fn killed(&mut self, id: InstanceId, result: io::Result<()>) {
        if let Err(e) = result {
            eprintln!(
                "arch-run serve: kill every process but init in {}: {e}",
                id_hex(&id)
            );
        }
        if let Some(s) = self.instances.get_mut(&id).and_then(|i| i.stop.as_mut())
            && s.phase == Phase::Killing
        {
            s.phase = Phase::KilledButInit;
            s.deadline = Instant::now() + spawn::INIT_AFTER_KILL;
        }
    }

    // ---- a run's end ----

    fn run_ended(&mut self, id: InstanceId) {
        let Some(i) = self.instances.get_mut(&id) else {
            return;
        };
        let Some(run) = i.run.take() else {
            return;
        };
        let mut setup_failures = Vec::new();
        match run.proc {
            Proc::Launched(mut l) => {
                let _ = l.init.wait();
                if let Ok(records) = l.rest_of_status() {
                    for r in records {
                        if let crate::handoff::Status::SetupFailed(t) = r {
                            setup_failures.push(t);
                        }
                    }
                }
            }
            // Not our child after a restart: systemd reaps it.
            Proc::Reattached(_) => {}
        }
        let log = spawn::log_path(&self.node.state, &id, i.st.start);
        let exit = logged_exit(&log);
        let ooms = run.cgroup.oom_kills().unwrap_or(i.st.oom_kills);
        let new_ooms = ooms.saturating_sub(i.st.oom_kills);
        i.st.oom_kills = ooms;
        i.st.state = State::Exited;
        i.st.init_pid = 0;
        i.st.exit = exit;
        i.entry_pid = 0;
        i.stop = None;
        let then = std::mem::replace(&mut i.then, Then::Nothing);
        if let Err(e) = self.dir.save(&i.st) {
            eprintln!("arch-run serve: save {}: {e}", id_hex(&id));
        }
        if let Err(e) = start::clean_up_run(&self.node.state, &id, i.st.slot) {
            eprintln!("arch-run serve: clean up the run of {}: {e}", id_hex(&id));
        }
        self.metrics.exits += 1;
        if !setup_failures.is_empty() {
            // The entry's own setup failed after init reported it started (for example its exec).
            self.event(
                id,
                EventKind::StartFailed {
                    code: "start-failed".into(),
                    message: message(&setup_failures.join("; ")),
                },
            );
        }
        if new_ooms > 0 {
            self.metrics.oom_kills += new_ooms;
            self.event(id, EventKind::OomKilled { count: ooms });
        }
        self.event(id, EventKind::Exited(exit));
        self.answer(id, Wait::Stopped, &Message::Reply(Reply::Ok(id)));
        if then == Then::Restart {
            self.start_again(id);
        }
    }

    fn drain_wake(&mut self) {
        let mut buf = [0u8; 256];
        // One read: the pipe is level-triggered, so anything left wakes the next poll.
        let _ = self.wake.read(&mut buf);
        while let Ok(d) = self.done.try_recv() {
            self.in_flight -= 1;
            match d {
                Done::Start { id, result } => self.start_finished(id, result),
                Done::Killed { id, result } => self.killed(id, result),
            }
        }
    }

    /// Every 5 s (decision 107): OOM kills in running instances, then the metrics file.
    fn tick(&mut self) {
        let mut rises = Vec::new();
        for (id, i) in self.instances.iter_mut() {
            if let Some(r) = &i.run
                && let Ok(n) = r.cgroup.oom_kills()
                && n > i.st.oom_kills
            {
                rises.push((*id, n, n - i.st.oom_kills));
                i.st.oom_kills = n;
            }
        }
        for (id, count, new) in rises {
            self.metrics.oom_kills += new;
            if let Some(i) = self.instances.get(&id)
                && let Err(e) = self.dir.save(&i.st)
            {
                eprintln!("arch-run serve: save {}: {e}", id_hex(&id));
            }
            self.event(id, EventKind::OomKilled { count });
        }
        let mut by_state = [0u64; 4];
        for i in self.instances.values() {
            by_state[i.st.state as usize - 1] += 1;
        }
        self.metrics.instances = by_state;
        if let Err(e) = metrics::write(&self.node.state, &self.metrics.text()) {
            eprintln!("arch-run serve: write {}: {e}", metrics::FILE);
        }
    }
}

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Binds the API socket, mode 0600. A leftover socket file from an earlier run is replaced; any other file there is
/// an error.
fn bind(path: &Path) -> Result<UnixListener, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() => {
            fs::remove_file(path).map_err(|e| format!("--socket {}: {e}", path.display()))?
        }
        Ok(_) => {
            return Err(format!(
                "--socket {} exists and is not a socket",
                path.display()
            ));
        }
        Err(_) => {}
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("--socket {}: {e}", dir.display()))?;
    }
    let l = UnixListener::bind(path).map_err(|e| format!("--socket {}: {e}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("--socket {}: {e}", path.display()))?;
    l.set_nonblocking(true)
        .map_err(|e| format!("--socket {}: {e}", path.display()))?;
    Ok(l)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    const GOOD: &str = "--trusted-keys /etc/arch-run/trusted --store /var/lib/arch-run/store --source \
                        /var/lib/arch-run/source --state /var/lib/arch-run/state --instance-subnet 10.200.0.0/24 \
                        --first-uid 1000000 --max-instances 100 --socket /run/arch-run/api.sock \
                        --instances-cgroup /sys/fs/cgroup/system.slice/arch-run-instances.service";

    #[test]
    fn the_state_directory_is_traverse_only_and_its_files_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("arch-run-state-modes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("logs")).unwrap();
        fs::set_permissions(dir.join("logs"), fs::Permissions::from_mode(0o755)).unwrap();
        prepare_state(&dir).unwrap();
        let mode = |sub: &str| fs::metadata(dir.join(sub)).unwrap().permissions().mode() & 0o7777;
        let got: Vec<u32> = ["", "roots", "instances", "logs"]
            .iter()
            .map(|s| mode(s))
            .collect();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(
            got,
            [0o711, 0o711, 0o700, 0o700],
            "an existing directory is set too"
        );
    }

    #[test]
    fn the_flags_are_read_and_checked() {
        let c = config(&args(GOOD)).unwrap();
        assert_eq!(c.plan.max, 100);
        assert_eq!(c.log_max_bytes, runlog::DEFAULT_MAX_BYTES);
        assert_eq!(c.socket, PathBuf::from("/run/arch-run/api.sock"));
        assert_eq!(
            c.instances_cgroup,
            PathBuf::from("/sys/fs/cgroup/system.slice/arch-run-instances.service")
        );
        let bad = [
            (
                GOOD.replace("--store /var", "--store var"),
                "--store must be an absolute path",
            ),
            (
                GOOD.replace(" --first-uid 1000000", ""),
                "--first-uid is required",
            ),
            (
                format!("{GOOD} --log-max-bytes 5"),
                "--log-max-bytes must be at least",
            ),
            (format!("{GOOD} --colour red"), "unknown flag --colour"),
            (
                GOOD.replace("/sys/fs/cgroup/system.slice", "/sys/fs/cgroupx"),
                "must be a cgroup under /sys/fs/cgroup",
            ),
            (
                GOOD.replace("system.slice/", "system.slice/../"),
                "must be a cgroup under /sys/fs/cgroup",
            ),
            (
                GOOD.replace(
                    "/sys/fs/cgroup/system.slice/arch-run-instances.service",
                    "/sys/fs/cgroup",
                ),
                "must be a cgroup under /sys/fs/cgroup",
            ),
        ];
        for (a, want) in bad {
            let e = config(&args(&a)).unwrap_err();
            assert!(e.contains(want), "{e:?} lacks {want:?}");
        }
    }

    #[test]
    fn messages_fit_the_api_text_rules() {
        let m = message("bad\nbyte é and \t tab");
        assert_eq!(m, "bad?byte ? and ? tab");
        assert_eq!(message(&"x".repeat(5000)).len(), api::MAX_MESSAGE);
        let e = error_reply("start-failed", &"é".repeat(2000));
        assert!(api::encode(&e).is_ok());
    }

    #[test]
    fn whole_frames_are_split_off_and_a_bad_length_closes() {
        let body = api::encode(&Message::Request(Request::Status(None))).unwrap();
        let mut inb = body.clone();
        inb.extend_from_slice(&body[..5]);
        let got = frames(&mut inb);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].as_ref().unwrap(), &body[4..]);
        assert_eq!(inb, body[..5]);
        let mut bad = 3u32.to_le_bytes().to_vec();
        bad.extend_from_slice(&[0; 3]);
        let got = frames(&mut bad);
        assert_eq!(got[0].as_ref().unwrap_err().code(), "bad-frame");
        assert!(bad.is_empty());
    }

    #[test]
    fn the_entry_is_found_by_its_inner_pid() {
        let dir = std::env::temp_dir().join(format!("arch-run-nspid-{}", std::process::id()));
        for (pid, ns) in [(500u32, "500\t7"), (501, "501\t2"), (502, "502")] {
            fs::create_dir_all(dir.join(pid.to_string())).unwrap();
            fs::write(
                dir.join(pid.to_string()).join("status"),
                format!("Name:\tx\nNSpid:\t{ns}\nTgid:\t{pid}\n"),
            )
            .unwrap();
        }
        assert_eq!(with_inner_pid(&dir, &[500, 501, 502], 2), Some(501));
        assert_eq!(with_inner_pid(&dir, &[500, 502], 2), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_last_exit_in_the_run_log_is_the_exit() {
        let dir = std::env::temp_dir().join(format!("arch-run-logged-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("1.cxl");
        let header = runlog::Header {
            instance: [7; 16],
            start: 1,
            unit: "probe".into(),
            release: "1".into(),
            node: "node-1".into(),
        };
        let w = runlog::Writer::create(&path, &header, runlog::MIN_MAX_BYTES).unwrap();
        assert_eq!(logged_exit(&path), Exit::None);
        w.finish(Exit::Signal(9)).unwrap();
        assert_eq!(logged_exit(&path), Exit::Signal(9));
        assert_eq!(logged_exit(&dir.join("missing.cxl")), Exit::None);
        fs::remove_dir_all(&dir).unwrap();
    }
}
