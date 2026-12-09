//! The init stage: `arch-run init`, PID 1 of an instance's new namespaces (JAM-727 decisions 43, 51 to 55, 63 to 66).
//!
//! The runner starts it with `clone3` and these descriptors: 0 `/dev/null`, 1 and 2 the output pipes, 3 the handoff
//! (read to its end, which arrives only after the runner has written the uid and gid maps and moved init into the
//! instance's cgroup), 4 the status pipe. Init then:
//!
//! 1. blocks CHLD, TERM, INT, HUP and QUIT, so they queue for `rt_sigtimedwait` (decision 66);
//! 2. builds the mount tree: everything private, the root bind-mounted, `/tmp` and `/dev` as tmpfs, the device
//!    nodes bind-mounted, a fresh `/proc`, the volumes, the secrets tmpfs; then the root read-only and `pivot_root`;
//! 3. sets the host name, and the network over rtnetlink (decision 65);
//! 4. forks the entry, which drops every capability, becomes uid and gid 1000, sets `no_new_privs` and seccomp,
//!    unblocks every signal and execs;
//! 5. forwards TERM, INT, HUP and QUIT to the entry, reaps every child, and when the entry exits writes its status
//!    on fd 4 and exits, which ends every process left in the namespace.
//!
//! Any failure before the exec is written on fd 4 as "setup failed" with the step that failed, and init exits 1.

use crate::api::Exit;
use crate::handoff::{Handoff, Net, Status};
use crate::rtnl;
use crossdb_sys::isolation::{self as iso, WaitStatus};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};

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
    let entry = iso::block_signals(&blocked)
        .map_err(|e| Failed(format!("block signals: {e}")))
        .and_then(|()| setup(&handoff))
        .and_then(|()| start_entry(&handoff, &status));
    let entry = match entry {
        Ok(pid) => pid,
        Err(Failed(m)) => {
            report(&mut status, &Status::SetupFailed(m));
            iso::exit_now(1)
        }
    };
    let exit = supervise(entry, &blocked);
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

fn receive(sock: &iso::RouteSocket, seq: u32, what: &str) -> Result<rtnl::Reply, Failed> {
    let mut buf = vec![0u8; 8192];
    let n = step(|| what.to_string(), sock.recv(&mut buf))?;
    match step(|| what.to_string(), rtnl::parse_reply(&buf[..n], seq))? {
        rtnl::Reply::Error(e) => Err(Failed(format!(
            "{what}: {}",
            std::io::Error::from_raw_os_error(e)
        ))),
        r => Ok(r),
    }
}

/// Sends one request and waits for its acknowledgement.
fn request(sock: &iso::RouteSocket, msg: &[u8], seq: u32, what: &str) -> Result<(), Failed> {
    step(|| what.to_string(), sock.send(msg))?;
    match receive(sock, seq, what)? {
        rtnl::Reply::Ack => Ok(()),
        other => Err(Failed(format!("{what}: unexpected reply {other:?}"))),
    }
}

/// Finds a link's index. The kernel answers with the link, then the acknowledgement `NLM_F_ACK` asked for.
fn index_of(sock: &iso::RouteSocket, seq: u32, name: &str) -> Result<i32, Failed> {
    let what = format!("find {name}");
    step(|| what.clone(), sock.send(&rtnl::get_link(seq, name)))?;
    let index = match receive(sock, seq, &what)? {
        rtnl::Reply::Link(i) => i,
        other => return Err(Failed(format!("{what}: unexpected reply {other:?}"))),
    };
    match receive(sock, seq, &what)? {
        rtnl::Reply::Ack => Ok(index),
        other => Err(Failed(format!("{what}: unexpected reply {other:?}"))),
    }
}

/// Decision 65: lo and the inner veth up, the address, the default route through the host end.
fn network(n: &Net) -> Result<(), Failed> {
    let sock = step(|| "netlink socket".into(), iso::RouteSocket::open())?;
    let lo = index_of(&sock, 1, "lo")?;
    request(&sock, &rtnl::link_up(2, lo), 2, "lo up")?;
    let index = index_of(&sock, 3, &n.interface)?;
    request(
        &sock,
        &rtnl::add_addr(4, index, n.address, n.prefix),
        4,
        "address",
    )?;
    request(&sock, &rtnl::link_up(5, index), 5, "interface up")?;
    request(
        &sock,
        &rtnl::add_default_route(6, index, n.gateway),
        6,
        "default route",
    )
}

/// Forks the entry (step 4). The child never returns: it execs or reports why it could not.
fn start_entry(h: &Handoff, status: &File) -> Result<i32, Failed> {
    let last_cap = step(
        || "read cap_last_cap".into(),
        iso::read_number(Path::new("/proc/sys/kernel/cap_last_cap")),
    )?;
    match step(|| "fork the entry".into(), iso::fork_single_threaded())? {
        Some(pid) => Ok(pid),
        None => {
            let failed = entry_child(h, last_cap as u32);
            let mut s = status;
            let _ = s.write_all(&Status::SetupFailed(failed).encode());
            iso::exit_now(127)
        }
    }
}

/// In the forked child: drop privileges, filter system calls, exec. Returns only the reason it failed.
fn entry_child(h: &Handoff, last_cap: u32) -> String {
    let r = (|| -> Result<std::io::Error, Failed> {
        step(
            || "drop the bounding set".into(),
            iso::drop_bounding_set(last_cap),
        )?;
        step(|| "set user and group".into(), iso::set_ids(h.uid, h.gid))?;
        step(|| "no_new_privs".into(), iso::set_no_new_privs())?;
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
            step(|| "seccomp".into(), iso::install_seccomp(&prog))?;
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

/// Step 5: waits for signals until the entry has exited, and returns how it ended.
fn supervise(entry: i32, blocked: &[i32]) -> Exit {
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
