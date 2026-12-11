//! `arch-run record` (JAM-727 decisions 73, 96 to 99, 104 and 110). Linux only, run as root, without the daemon.
//!
//! It starts one instance of an artifact through the same start code `serve` uses ([`start::start`]), with the
//! recording filter: the entry installs a user-notification filter that stops every system call, keeping its
//! listener open until its exec (decision 99). The recorder finds the entry from init's handshake (decision 105),
//! finds the listener in `/proc/<entry>/fd`, copies it with `pidfd_getfd`, and lets every call run while it notes its
//! number, until no process holds the filter. Then it writes the names to `--out` and prints what they add to or miss
//! from the checked-in list for the runtime kind (decision 98). Nobody's list changes until a person copies them.
//!
//! **Its node** (decision 110): `serve`'s node flags, slot 0 of the uid and address plan, and its own cgroup
//! `/sys/fs/cgroup/arch-run-record/`, made at start (refused if it exists) and removed at the end. It refuses a state
//! directory that holds instances, so slot 0 can't clash with a running `serve`.
//!
//! The first SIGINT or SIGTERM sends SIGTERM to init, which forwards it to the entry; a second kills the cgroup.

use crate::api::{Exit, InstanceId};
use crate::cgroup::Tree;
use crate::client::{parse_secret, parse_volume};
use crate::flags::{Flags, Times};
use crate::handoff::Status;
use crate::record::{self, LISTENER_LINK};
use crate::seccomp::Arch;
use crate::serve::{CGROUP_MOUNT, START_LIMIT, logged_exit};
use crate::slots::{Plan, Subnet};
use crate::spawn::EntryStart;
use crate::start::{self, Filter, Node};
use crate::state::{self, id_hex};
use crate::{api, runlog};
use arch_artifact::keyfile;
use arch_artifact::store::Store;
use crossdb_sys::isolation::{self as iso, Child, Listener};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The flags `record` takes.
pub const FLAGS: &[(&str, Times)] = &[
    ("trusted-keys", Times::Once),
    ("store", Times::Once),
    ("source", Times::Once),
    ("state", Times::Once),
    ("instance-subnet", Times::Once),
    ("first-uid", Times::Once),
    ("log-max-bytes", Times::Once),
    ("unit", Times::Once),
    ("release", Times::Once),
    ("out", Times::Once),
    ("volume", Times::Many),
    ("secret", Times::Many),
];

pub const USAGE: &str = "  arch-run record  --trusted-keys F --store D --source D --state D --instance-subnet CIDR --first-uid N \
--unit U --release R --out FILE [--volume /host:/mount[:ro]]... [--secret NAME=/file]... [--log-max-bytes N]";

/// Decision 110: the cgroup `record` makes for itself.
pub const CGROUP: &str = "arch-run-record";

fn absolute(f: &Flags, name: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(f.required(name)?);
    if !p.is_absolute() {
        return Err(format!("--{name} must be an absolute path"));
    }
    Ok(p)
}

/// Whether `<state>/instances/` holds any state file.
fn holds_instances(state: &Path) -> bool {
    fs::read_dir(state.join("instances"))
        .map(|d| {
            d.flatten()
                .any(|e| e.path().extension().is_some_and(|x| x == state::EXT))
        })
        .unwrap_or(false)
}

/// A random, non-zero instance ID from the kernel's random source.
fn new_id() -> Result<InstanceId, String> {
    let mut id = [0u8; 16];
    while id == [0; 16] {
        fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut id))
            .map_err(|e| format!("/dev/urandom: {e}"))?;
    }
    Ok(id)
}

/// Waits until the entry holds its listener, or has ended without one (its setup failed before its filter).
fn wait_for_listener(entry: u32, limit: Duration) -> Result<i32, String> {
    let end = Instant::now() + limit;
    loop {
        match record::listener_fd(Path::new("/proc"), entry) {
            Ok(Some(fd)) => return Ok(fd),
            Ok(None) => {}
            Err(e) => {
                return Err(format!(
                    "the entry ended before it installed its filter: {e}"
                ));
            }
        }
        if Instant::now() >= end {
            return Err(format!(
                "the entry held no {LISTENER_LINK:?} descriptor after {limit:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `record`.
pub fn run(args: &[String]) -> Result<(), String> {
    let f = Flags::parse(args, FLAGS)?;
    let state_dir = absolute(&f, "state")?;
    let out = PathBuf::from(f.required("out")?);
    let unit = f.required("unit")?.to_string();
    let release = f.required("release")?.to_string();
    let subnet = Subnet::parse(f.required("instance-subnet")?)?;
    let first_uid = f
        .required("first-uid")?
        .parse()
        .map_err(|_| "--first-uid is not a number in range".to_string())?;
    let plan = Plan::new(first_uid, subnet, 1)?;
    let log_max_bytes = f.number("log-max-bytes", runlog::DEFAULT_MAX_BYTES)?;
    let mut volumes = f
        .all("volume")
        .into_iter()
        .map(parse_volume)
        .collect::<Result<Vec<_>, _>>()?;
    volumes.sort_by(|a, b| a.mount.cmp(&b.mount));
    api::check_volumes(&volumes).map_err(|e| e.to_string())?;
    let mut secrets = f
        .all("secret")
        .into_iter()
        .map(|s| parse_secret(s, |p| fs::read(p)))
        .collect::<Result<Vec<_>, _>>()?;
    secrets.sort_by(|a, b| a.name.cmp(&b.name));

    if fs::metadata("/proc/self").map_err(|e| e.to_string())?.uid() != 0 {
        return Err("arch-run record must run as root".into());
    }
    if out.exists() {
        return Err(format!("--out {} already exists", out.display()));
    }
    if holds_instances(&state_dir) {
        return Err(format!(
            "{} holds instances of a runner; record with a state directory of its own",
            state_dir.join("instances").display()
        ));
    }
    let arch = Arch::native().ok_or("this architecture has no system call table")?;
    let trusted =
        keyfile::read_trusted(&absolute(&f, "trusted-keys")?).map_err(|e| e.to_string())?;
    let store = Store::open(&absolute(&f, "store")?).map_err(|e| format!("--store: {e}"))?;
    let source = Store::open(&absolute(&f, "source")?).map_err(|e| format!("--source: {e}"))?;
    fs::create_dir_all(&state_dir).map_err(|e| format!("--state: {e}"))?;
    let cg_root = Path::new(CGROUP_MOUNT).join(CGROUP);
    fs::create_dir(&cg_root).map_err(|e| {
        format!(
            "{}: {e} (another record running, or left by one that was killed: remove it with rmdir)",
            cg_root.display()
        )
    })?;
    let result = (|| {
        let tree = Tree::adopt_at(cg_root.clone()).map_err(|e| e.to_string())?;
        let node = Node {
            exe: PathBuf::from("/proc/self/exe"),
            store,
            source,
            trusted,
            state: state_dir.clone(),
            tree,
            log_max_bytes,
            node: fs::read_to_string("/proc/sys/kernel/hostname")
                .map_err(|e| e.to_string())?
                .trim()
                .to_string(),
        };
        record_one(
            &node, &plan, arch, &unit, &release, &volumes, &secrets, &out,
        )
    })();
    remove_cgroup_tree(&cg_root);
    result
}

/// Removes the record cgroup and its children, deepest first. Each must be empty by now.
fn remove_cgroup_tree(root: &Path) {
    fn walk(dir: &Path) {
        if let Ok(d) = fs::read_dir(dir) {
            for e in d.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    walk(&e.path());
                }
            }
        }
        if let Err(e) = fs::remove_dir(dir) {
            eprintln!("arch-run record: remove {}: {e}", dir.display());
        }
    }
    // This process never joined it (it stays in the cgroup it was started in), so only empty cgroups are left.
    walk(root);
}

#[allow(clippy::too_many_arguments)]
fn record_one(
    node: &Node,
    plan: &Plan,
    arch: Arch,
    unit: &str,
    release: &str,
    volumes: &[api::Volume],
    secrets: &[api::Secret],
    out: &Path,
) -> Result<(), String> {
    let id = new_id()?;
    let m = start::open_artifact(node, unit, release).map_err(|e| e.to_string())?;
    let runtime = m.runtime;
    let mut s = start::start(
        node,
        &start::Request {
            id,
            unit,
            release,
            volumes,
            secrets,
            start: 1,
            slot: 0,
            uid_base: plan.uid_base(0),
            address: plan.address(0),
            filter: Filter::Record,
        },
        m,
    )
    .map_err(|e| e.to_string())?;
    let init_pid = s.launched.init.pid();
    let cgroup_dir = s.cgroup.dir().to_path_buf();
    // Ctrl-C: the first asks init to stop the entry, the second kills the instance.
    iso::block_signals(&[iso::SIGINT, iso::SIGTERM]).map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let mut first = true;
        loop {
            if iso::wait_signal(&[iso::SIGINT, iso::SIGTERM]).is_err() {
                continue;
            }
            if first {
                eprintln!("arch-run record: stopping the entry (again to kill it)");
                let _ = iso::kill(init_pid, iso::SIGTERM);
                first = false;
            } else {
                let _ = fs::write(cgroup_dir.join("cgroup.kill"), "1");
            }
        }
    });
    let finish = |s: &mut start::Started| -> Exit {
        let _ = s.launched.init.wait();
        let _ = start::clean_up_run(&node.state, &id, 0);
        logged_exit(&s.log)
    };
    let entry = match s.launched.await_entry(START_LIMIT) {
        Ok(EntryStart::Running(pid)) => pid,
        Ok(EntryStart::Failed(records)) => {
            finish(&mut s);
            let _ = s.cgroup.remove();
            return Err(format!("start-failed: {records:?}"));
        }
        Err(e) => {
            let _ = s.cgroup.kill();
            finish(&mut s);
            let _ = s.cgroup.remove();
            return Err(format!("start-failed: init did not start the entry: {e}"));
        }
    };
    eprintln!(
        "arch-run record: {unit} {release} running as instance {} (entry pid {entry}); recording until it exits",
        id_hex(&id)
    );
    let collected = (|| -> Result<_, String> {
        let fd = wait_for_listener(entry, START_LIMIT)?;
        let child = Child::open(entry as i32).map_err(|e| format!("pidfd of the entry: {e}"))?;
        let copy = child
            .get_fd(fd)
            .map_err(|e| format!("pidfd_getfd of the listener: {e}"))?;
        let listener = Listener::new(copy).map_err(|e| e.to_string())?;
        record::collect(&listener, arch).map_err(|e| e.to_string())
    })();
    if collected.is_err() {
        // The entry may be stopped at a call nobody will answer: end it.
        let _ = s.cgroup.kill();
    }
    let exit = finish(&mut s);
    let setup: Vec<String> = s
        .launched
        .rest_of_status()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| match r {
            Status::SetupFailed(t) => Some(t),
            _ => None,
        })
        .collect();
    let _ = s.cgroup.remove();
    let (numbers, foreign) = collected?;
    let names = record::names(arch, numbers);
    let kind = start::profile(runtime);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out)
        .map_err(|e| format!("--out {}: {e}", out.display()))?;
    file.write_all(record::file_text(kind, arch, &names).as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("--out {}: {e}", out.display()))?;
    print!(
        "{}",
        record::report(&record::diff(&names, &start::allow_list(runtime, arch)))
    );
    println!(
        "{} names written to {}; {foreign} calls in another architecture's mode not kept; entry exit: {exit:?}; run log \
         {}",
        names.len(),
        out.display(),
        s.log.display()
    );
    for t in setup {
        println!("setup failed: {t}");
    }
    Ok(())
}
