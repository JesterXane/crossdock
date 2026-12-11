//! The init stage: `arch-run init`, PID 1 of an instance's new namespaces (JAM-727 decisions 43, 51 to 55, 63 to 66,
//! 80 and 82).
//!
//! The runner starts it with `clone3` and these descriptors: 0, 1 and 2 `/dev/null`, 3 the handoff (read to its end,
//! which arrives only after the runner has written the uid and gid maps, moved init into the instance's cgroup and
//! set its `oom_score_adj` to -1000), 4 the status pipe, 5 the run log, holding only its header, 6 the go-ahead pipe.
//! Init then:
//!
//! 1. blocks CHLD, TERM, INT, HUP and QUIT, so they queue for `rt_sigtimedwait` (decision 66);
//! 2. builds the mount tree: everything private, the root bind-mounted, `/tmp` and `/dev` as tmpfs, the device
//!    nodes bind-mounted, a fresh `/proc`, the volumes, the secrets tmpfs; then the root read-only and `pivot_root`;
//! 3. sets the host name, and the network over rtnetlink (decision 65);
//! 4. forks the entry with its standard output and error on two pipes; the entry drops every capability, becomes uid
//!    and gid 1000, sets `no_new_privs` and seccomp, unblocks every signal and execs. Init writes "entry started" on
//!    fd 4 and reads fd 6 until the runner's go-ahead byte or end of file (decision 105): it reaps nothing before
//!    then, so the runner can read the entry's host pid from init's children list;
//! 5. reads both pipes in two threads and appends each line to the run log (decision 80), forwards TERM, INT, HUP
//!    and QUIT to the entry and reaps every child. When the entry exits, init kills every process left in the
//!    namespace, so the pipes reach their end, writes the remaining lines, `dropped` and the `exit` record, syncs
//!    the log, writes the exit on fd 4 and exits. The runner never kills init in a stop or an OOM kill
//!    (decision 82), so the log always ends with the entry's exit.
//!
//! Any failure before the exec is written on fd 4 as "setup failed" with the step that failed, and init exits 1.

use crate::api::Exit;
use crate::handoff::{Handoff, Net, Status};
use crate::rtnl;
use crate::runlog::{Lines, Stream, Writer};
use crossdb_sys::isolation::{self as iso, WaitStatus};
use std::fs::{self, File};
use std::io::{PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const FORWARDED: [i32; 4] = [iso::SIGTERM, iso::SIGINT, iso::SIGHUP, iso::SIGQUIT];
const DEVICES: [&str; 6] = ["null", "zero", "full", "random", "urandom", "tty"];

/// A setup step that failed: which step, and the error.
struct Failed(String);

fn step<T, E: std::fmt::Display>(
    what: impl FnOnce() -> String,
    r: Result<T, E>,
) -> Result<T, Failed> {
    r.map_err(|e| Failed(format!("{}: {e}", what())))
}

fn report(status: &mut File, s: &Status) {
    // One write of under PIPE_BUF bytes (handoff::MAX_STATUS_TEXT); if the runner is gone there is no one to tell.
    let _ = status.write_all(&s.encode());
}

/// Runs the init stage. Never returns.
pub fn main() -> ! {
    // Adopt the inherited descriptors first, before anything else opens a file (decision 63).
    let handoff = iso::adopt_inherited_fd(3);
    let status = iso::adopt_inherited_fd(4);
    let log = iso::adopt_inherited_fd(5);
    let go = iso::adopt_inherited_fd(6);
    let mut status = match status {
        Ok(fd) => File::from(fd),
        Err(_) => iso::exit_now(1),
    };
    let handoff = match handoff
        .map_err(|e| Failed(format!("handoff descriptor: {e}")))
        .and_then(read_handoff)
    {
        Ok(h) => h,
        Err(Failed(m)) => {
            report(&mut status, &Status::SetupFailed(m));
            iso::exit_now(1)
        }
    };
    let mut blocked = vec![iso::SIGCHLD];
    blocked.extend(FORWARDED);
    let started = log
        .map_err(|e| Failed(format!("run log descriptor: {e}")))
        .and_then(|fd| {
            step(
                || "open the run log".into(),
                Writer::after_header(File::from(fd), handoff.log_max_bytes),
            )
        })
        .and_then(|w| {
            step(|| "block signals".into(), iso::block_signals(&blocked))?;
            let go = step(|| "go-ahead descriptor".into(), go)?;
            setup(&handoff)?;
            let entry = start_entry(&handoff, &status)?;
            report(&mut status, &Status::EntryStarted);
            // One byte, or end of file if the runner is gone; either way init goes on, so the entry is supervised.
            let _ = File::from(go).read(&mut [0u8; 1]);
            Ok((w, entry))
        });
    let (writer, entry) = match started {
        Ok(s) => s,
        Err(Failed(m)) => {
            report(&mut status, &Status::SetupFailed(m));
            iso::exit_now(1)
        }
    };
    let exit = supervise(entry, &blocked, writer);
    report(&mut status, &Status::Exited(exit));
    iso::exit_now(0)
}

fn read_handoff(fd: OwnedFd) -> Result<Handoff, Failed> {
    let mut b = Vec::new();
    step(|| "read handoff".into(), File::from(fd).read_to_end(&mut b))?;
    step(|| "decode handoff".into(), Handoff::decode(&b))
}

/// The path of `inside` (an absolute path inside the instance) under the root directory.
fn under(root: &Path, inside: &str) -> PathBuf {
    root.join(inside.trim_start_matches('/'))
}

fn mount(
    src: Option<&Path>,
    target: &Path,
    fstype: Option<&str>,
    flags: u64,
    data: Option<&str>,
) -> Result<(), Failed> {
    step(
        || format!("mount {}", target.display()),
        iso::mount(src, target, fstype, flags, data),
    )
}

fn setup(h: &Handoff) -> Result<(), Failed> {
    let root = PathBuf::from(&h.root);
    // Nothing done here propagates back to the host's mounts.
    mount(
        None,
        Path::new("/"),
        None,
        iso::MS_REC | iso::MS_PRIVATE,
        None,
    )?;
    // The root must be a mount point for pivot_root.
    mount(Some(&root), &root, None, iso::MS_BIND | iso::MS_REC, None)?;
    // Decision 51: /tmp is memory only and counts against memory.max.
    mount(
        Some(Path::new("tmpfs")),
        &root.join("tmp"),
        Some("tmpfs"),
        iso::MS_NOSUID | iso::MS_NODEV,
        Some("mode=1777"),
    )?;
    // Decision 55: a minimal /dev.
    let dev = root.join("dev");
    mount(
        Some(Path::new("tmpfs")),
        &dev,
        Some("tmpfs"),
        iso::MS_NOSUID | iso::MS_NOEXEC,
        Some("mode=755"),
    )?;
    for d in DEVICES {
        let node = dev.join(d);
        step(|| format!("create {}", node.display()), File::create(&node))?;
        mount(
            Some(&Path::new("/dev").join(d)),
            &node,
            None,
            iso::MS_BIND,
            None,
        )?;
    }
    for (link, to) in [
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        step(|| format!("link /dev/{link}"), symlink(to, dev.join(link)))?;
    }
    let shm = dev.join("shm");
    step(|| "create /dev/shm".into(), fs::create_dir(&shm))?;
    mount(
        Some(Path::new("tmpfs")),
        &shm,
        Some("tmpfs"),
        iso::MS_NOSUID | iso::MS_NODEV,
        Some("mode=1777"),
    )?;
    // A /proc for the instance's own pid namespace.
    mount(
        Some(Path::new("proc")),
        &root.join("proc"),
        Some("proc"),
        iso::MS_NOSUID | iso::MS_NODEV | iso::MS_NOEXEC,
        None,
    )?;
    for v in &h.volumes {
        let target = under(&root, &v.mount);
        mount(
            Some(Path::new(&v.host)),
            &target,
            None,
            iso::MS_BIND | iso::MS_REC,
            None,
        )?;
        if v.read_only {
            step(
                || format!("read-only {}", v.mount),
                iso::remount_read_only(&target, iso::MS_NOSUID | iso::MS_NODEV),
            )?;
        }
    }
    secrets(h, &root)?;
    // The root itself read-only (decision 9); the mounts above it keep their own flags.
    step(
        || "read-only root".into(),
        iso::remount_read_only(&root, iso::MS_NOSUID | iso::MS_NODEV),
    )?;
    step(|| "chdir to root".into(), std::env::set_current_dir(&root))?;
    // pivot_root(".", ".") stacks the old root under the new one; detaching it leaves only the new root
    // (`man 2 pivot_root`, "NOTES").
    step(
        || "pivot_root".into(),
        iso::pivot_root(Path::new("."), Path::new(".")),
    )?;
    step(
        || "detach old root".into(),
        iso::unmount(Path::new("."), iso::MNT_DETACH),
    )?;
    step(|| "chdir /".into(), std::env::set_current_dir("/"))?;
    step(|| "host name".into(), iso::set_hostname(&h.hostname))?;
    if let Some(n) = &h.net {
        network(n)?;
    }
    Ok(())
}

/// Decision 17: a memory-only tmpfs at /run/secrets, files readable only by the instance's user, then read-only.
fn secrets(h: &Handoff, root: &Path) -> Result<(), Failed> {
    let dir = root.join("run/secrets");
    let opts = format!("mode=0500,uid={},gid={}", h.uid, h.gid);
    mount(
        Some(Path::new("tmpfs")),
        &dir,
        Some("tmpfs"),
        iso::MS_NOSUID | iso::MS_NODEV | iso::MS_NOEXEC,
        Some(&opts),
    )?;
    for s in &h.secrets {
        let p = dir.join(&s.name);
        let write = || -> std::io::Result<()> {
            let mut f = File::create(&p)?;
            f.write_all(&s.value)?;
            f.set_permissions(fs::Permissions::from_mode(0o400))?;
            chown(&p, Some(h.uid), Some(h.gid))
        };
        step(|| format!("secret {}", s.name), write())?;
    }
    step(
        || "read-only /run/secrets".into(),
        iso::remount_read_only(&dir, iso::MS_NOSUID | iso::MS_NODEV | iso::MS_NOEXEC),
    )
}

/// Decision 65: lo and the inner veth up, the address, the default route through the host end.
fn network(n: &Net) -> Result<(), Failed> {
    let mut c = step(|| "netlink socket".into(), rtnl::Conn::open())?;
    let lo = step(|| "find lo".into(), c.index_of("lo"))?;
    step(
        || "lo up".into(),
        c.request("lo up", |s| rtnl::link_up(s, lo)),
    )?;
    let index = step(|| format!("find {}", n.interface), c.index_of(&n.interface))?;
    let r = c
        .request("address", |s| rtnl::add_addr(s, index, n.address, n.prefix))
        .and_then(|()| c.request("interface up", |s| rtnl::link_up(s, index)))
        .and_then(|()| {
            c.request("default route", |s| {
                rtnl::add_default_route(s, index, n.gateway)
            })
        });
    step(|| "network".into(), r)
}

/// The running entry: its pid, and the read ends of its standard output and error.
struct Entry {
    pid: i32,
    out: PipeReader,
    err: PipeReader,
}

/// Forks the entry (step 4). The child never returns: it execs or reports why it could not.
fn start_entry(h: &Handoff, status: &File) -> Result<Entry, Failed> {
    let last_cap = step(
        || "read cap_last_cap".into(),
        iso::read_number(Path::new("/proc/sys/kernel/cap_last_cap")),
    )?;
    // Both ends are close-on-exec; the child's copies on 1 and 2 are not.
    let (out, out_w) = step(|| "stdout pipe".into(), std::io::pipe())?;
    let (err, err_w) = step(|| "stderr pipe".into(), std::io::pipe())?;
    match step(|| "fork the entry".into(), iso::fork_single_threaded())? {
        Some(pid) => {
            drop((out_w, err_w));
            Ok(Entry { pid, out, err })
        }
        None => {
            let failed = entry_child(h, last_cap as u32, &out_w, &err_w);
            let mut s = status;
            let _ = s.write_all(&Status::SetupFailed(failed).encode());
            iso::exit_now(127)
        }
    }
}

/// In the forked child: drop privileges, filter system calls, exec. Returns only the reason it failed.
fn entry_child(h: &Handoff, last_cap: u32, out: &PipeWriter, err: &PipeWriter) -> String {
    let r = (|| -> Result<std::io::Error, Failed> {
        step(|| "stdout".into(), iso::redirect_stdio(out.as_fd(), 1))?;
        step(|| "stderr".into(), iso::redirect_stdio(err.as_fd(), 2))?;
        // Decision 82 protects init alone: the -1000 it was given is inherited across fork and exec (`man 5 proc`,
        // /proc/pid/oom_score_adj), so the entry goes back to 0 and stays killable. Raising it needs no privilege.
        step(
            || "oom_score_adj".into(),
            std::fs::write("/proc/self/oom_score_adj", "0"),
        )?;
        step(
            || "drop the bounding set".into(),
            iso::drop_bounding_set(last_cap),
        )?;
        step(|| "set user and group".into(), iso::set_ids(h.uid, h.gid))?;
        step(|| "no_new_privs".into(), iso::set_no_new_privs())?;
        // Kept open until the exec, which closes it (the kernel makes it close-on-exec): the recorder copies it
        // first, because the next call this process makes stops until the recorder lets it run (decision 99).
        let mut _listener = None;
        if !h.seccomp.is_empty() {
            let prog: Vec<iso::SockFilter> = h
                .seccomp
                .iter()
                .map(|i| iso::SockFilter {
                    code: i.code,
                    jt: i.jt,
                    jf: i.jf,
                    k: i.k,
                })
                .collect();
            if h.record {
                _listener = Some(step(
                    || "seccomp recording filter".into(),
                    iso::install_seccomp_listener(&prog),
                )?);
            } else {
                step(|| "seccomp".into(), iso::install_seccomp(&prog))?;
            }
        }
        // Rust's runtime ignores SIGPIPE, and an ignored signal stays ignored across exec.
        step(|| "reset SIGPIPE".into(), iso::reset_signal(iso::SIGPIPE))?;
        step(|| "unblock signals".into(), iso::unblock_all_signals())?;
        let path = format!("/{}", h.entry);
        let mut argv: Vec<&[u8]> = vec![path.as_bytes()];
        argv.extend(h.args.iter().map(|a| a.as_bytes()));
        let env: Vec<String> = h.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let envp: Vec<&[u8]> = env.iter().map(|e| e.as_bytes()).collect();
        Ok(iso::exec(Path::new(&path), &argv, &envp))
    })();
    match r {
        Ok(e) => format!("exec /{}: {e}", h.entry),
        Err(Failed(m)) => m,
    }
}

/// Reads one stream to its end, appending each line to the log.
fn pump(stream: Stream, mut pipe: PipeReader, log: &Mutex<Writer>) {
    let mut lines = Lines::default();
    let mut buf = vec![0u8; 65_536];
    let put = |parts: Vec<(Vec<u8>, bool)>| {
        if parts.is_empty() {
            return;
        }
        let mut w = log.lock().unwrap_or_else(|p| p.into_inner());
        for (bytes, open) in parts {
            // A full disk or another write error loses the line; there is no one to tell but the log itself.
            let _ = w.line(stream, bytes, open);
        }
    };
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => put(lines.feed(&buf[..n])),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    put(lines.finish().into_iter().collect());
}

/// Step 5: logs the entry's output, forwards signals until the entry has exited, then ends the log with its exit.
fn supervise(entry: Entry, blocked: &[i32], writer: Writer) -> Exit {
    let log = Arc::new(Mutex::new(writer));
    let readers: Vec<_> = [(Stream::Stdout, entry.out), (Stream::Stderr, entry.err)]
        .into_iter()
        .map(|(stream, pipe)| {
            let log = Arc::clone(&log);
            // Threads start with this thread's signal mask, so the blocked signals still queue for wait_signal.
            std::thread::spawn(move || pump(stream, pipe, &log))
        })
        .collect();
    let exit = wait_for_entry(entry.pid, blocked);
    // Anything the entry left behind still holds the pipes' write ends; as PID 1, kill(-1) reaches every other
    // process in the namespace (`man 2 kill`), so the pipes reach their end.
    let _ = iso::kill(-1, iso::SIGKILL);
    while let Ok(Some(_)) = iso::reap(true) {}
    for r in readers {
        let _ = r.join();
    }
    if let Ok(m) = Arc::try_unwrap(log) {
        let _ = m
            .into_inner()
            .unwrap_or_else(|p| p.into_inner())
            .finish(exit);
    }
    exit
}

/// Waits for signals until the entry has exited, and returns how it ended.
fn wait_for_entry(entry: i32, blocked: &[i32]) -> Exit {
    loop {
        let sig = match iso::wait_signal(blocked) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if sig != iso::SIGCHLD {
            let _ = iso::kill(entry, sig);
            continue;
        }
        let mut ended = None;
        while let Ok(Some((pid, ws))) = iso::reap(false) {
            if pid == entry {
                ended = Some(ws);
            }
        }
        if let Some(ws) = ended {
            return match ws {
                WaitStatus::Exited(c) => Exit::Code(c as u8),
                WaitStatus::Signaled(s) => Exit::Signal(s as u8),
            };
        }
    }
}
