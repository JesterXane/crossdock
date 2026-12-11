//! Starting an instance's init stage, and stopping it (JAM-727 decisions 13, 43, 65, 68, 80 and 82). Linux only.
//!
//! [`launch`] in order:
//!
//! 1. `clone3` into six new namespaces (`isolation::spawn_gated`); the child waits at a gate before it execs
//!    `<exe> init` with descriptors 0 to 2 on `/dev/null`, 3 the handoff pipe, 4 the status pipe and 5 the run log
//!    (its header already written), 6 the go-ahead pipe (decision 105);
//! 2. the uid and gid maps: inside 0 to 65,535 onto the slot's host range (`man 7 user_namespaces`);
//! 3. the child into the instance's cgroup, and its `oom_score_adj` to -1000 so a group OOM kill spares it
//!    (decision 82; [Control Group v2](https://docs.kernel.org/admin-guide/cgroup-v2.html), `memory.oom.group`);
//! 4. the gate opened: the child becomes uid and gid 0 of its user namespace and execs init, which keeps its
//!    capabilities there because it is root in that namespace at the exec (`man 7 capabilities`);
//! 5. the veth pair: the peer made directly in init's network namespace as `eth0`, the host end given the gateway
//!    address and a /32 route to the instance (decision 68);
//! 6. the handoff, written and closed, which lets init go on.
//!
//! If a step fails, init is killed and reaped and the host link removed, so nothing is left behind.

use crate::api::InstanceId;
use crate::cgroup::Cgroup;
use crate::handoff::{Handoff, Status};
use crate::rtnl;
use crate::slots::{GATEWAY, UIDS_PER_INSTANCE};
use crossdb_sys::isolation::{self as iso, Child};
use std::fs::{self, File, OpenOptions};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long the runner waits, after killing every process but init, for init to write the exit and end before it
/// falls back to `cgroup.kill` (decisions 82 and 86).
pub const INIT_AFTER_KILL: Duration = Duration::from_millis(INIT_AFTER_KILL_MS);
/// Decision 86: 10 s. In that time init only reaps, writes the exit record and syncs the log once.
pub const INIT_AFTER_KILL_MS: u64 = 10_000;

/// What one start needs.
#[derive(Debug)]
pub struct Spec<'a> {
    pub id: InstanceId,
    /// The runner's own binary: `/proc/self/exe` in the daemon, the built `arch-run` in tests.
    pub exe: PathBuf,
    pub uid_base: u32,
    pub address: [u8; 4],
    /// The host end of the veth pair (`slots::host_interface`).
    pub host_interface: String,
    /// What init is told; its `net` names the inner end, `eth0`.
    pub handoff: Handoff,
    /// The run log, holding only its header (`runlog::Writer::create_file`).
    pub log: File,
    pub cgroup: &'a Cgroup,
}

/// A started instance: its init, the read end of the status pipe and the write end of the go-ahead pipe.
#[derive(Debug)]
pub struct Launched {
    pub init: Child,
    pub status: PipeReader,
    /// Init waits on this after "entry started" (decision 105).
    go: PipeWriter,
    /// Status bytes read but not yet decoded, and records decoded before "entry started".
    partial: Vec<u8>,
    early: Vec<Status>,
}

/// The entry's host pid, read from init's children list while init waits for the go-ahead (decision 105). Init has
/// forked exactly one child by then, and reaps nothing before the go-ahead, so the list holds only the entry, alive or
/// a zombie (`man 5 proc`, `/proc/pid/task/tid/children`).
pub fn entry_pid(init: u32) -> io::Result<u32> {
    let path = format!("/proc/{init}/task/{init}/children");
    let text = fs::read_to_string(&path)?;
    parse_children(&text)
        .ok_or_else(|| io::Error::other(format!("{path}: expected one child, read {text:?}")))
}

fn parse_children(text: &str) -> Option<u32> {
    let mut it = text.split_ascii_whitespace();
    let pid = it.next()?.parse().ok()?;
    it.next().is_none().then_some(pid)
}

/// How the wait for the entry ended ([`Launched::await_entry`]).
#[derive(Debug, PartialEq, Eq)]
pub enum EntryStart {
    /// The entry was forked; its host pid. Init has been given the go-ahead.
    Running(u32),
    /// Init ended without forking the entry; what it wrote (normally one "setup failed").
    Failed(Vec<Status>),
}

impl Launched {
    /// Reads init's status records until "entry started", reads the entry's host pid and gives init the go-ahead
    /// (decision 105). Records read on the way (the entry's own "setup failed" can come first) are kept for
    /// [`Launched::rest_of_status`]. Times out after `limit` with `TimedOut`; the caller then stops the instance.
    pub fn await_entry(&mut self, limit: Duration) -> io::Result<EntryStart> {
        let end = Instant::now() + limit;
        let mut buf = [0u8; 4096];
        loop {
            while let Some((rec, n)) =
                Status::decode_next(&self.partial).map_err(io::Error::other)?
            {
                self.partial.drain(..n);
                if rec == Status::EntryStarted {
                    let pid = entry_pid(self.init.pid() as u32);
                    go_ahead(&mut self.go);
                    return pid.map(EntryStart::Running);
                }
                self.early.push(rec);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "init did not start the entry",
                ));
            }
            let mut fds = [iso::PollEntry {
                fd: self.status.as_raw_fd(),
                events: iso::POLL_IN,
                revents: 0,
            }];
            if iso::poll(&mut fds, left.as_millis().min(i32::MAX as u128) as i32)? == 0 {
                continue;
            }
            match self.status.read(&mut buf) {
                Ok(0) => {
                    if !self.partial.is_empty() {
                        return Err(io::Error::other("init's status ends inside a record"));
                    }
                    return Ok(EntryStart::Failed(std::mem::take(&mut self.early)));
                }
                Ok(n) => self.partial.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Every status record not yet returned, once init has exited: those kept by [`Launched::await_entry`], then the
    /// rest of the pipe to its end.
    pub fn rest_of_status(&mut self) -> io::Result<Vec<Status>> {
        self.status.read_to_end(&mut self.partial)?;
        let mut all = std::mem::take(&mut self.early);
        all.extend(
            Status::decode_all(&std::mem::take(&mut self.partial)).map_err(io::Error::other)?,
        );
        Ok(all)
    }
}

/// Lets init go on after "entry started" (decision 105). A failed write means init has ended; nothing is lost.
fn go_ahead(go: &mut PipeWriter) {
    let _ = go.write_all(b"g");
}

fn context<T>(what: &str, r: io::Result<T>) -> io::Result<T> {
    r.map_err(|e| io::Error::new(e.kind(), format!("{what}: {e}")))
}

fn dev_null() -> io::Result<OwnedFd> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?
        .into())
}

/// Starts an instance's init stage (steps 1 to 5 above).
pub fn launch(spec: Spec<'_>) -> io::Result<Launched> {
    let (handoff_r, mut handoff_w) = std::io::pipe()?;
    let (status_r, status_w) = std::io::pipe()?;
    let (gate_r, mut gate_w) = std::io::pipe()?;
    let (go_r, go_w) = std::io::pipe()?;
    let fds: Vec<(OwnedFd, i32)> = vec![
        (dev_null()?, 0),
        (dev_null()?, 1),
        (dev_null()?, 2),
        (handoff_r.into(), 3),
        (status_w.into(), 4),
        (spec.log.into(), 5),
        (go_r.into(), 6),
    ];
    let init = context(
        "clone3",
        iso::spawn_gated(
            iso::ALL_NAMESPACES,
            &spec.exe,
            &[b"arch-run".as_slice(), b"init".as_slice()],
            &[],
            fds,
            gate_r.into(),
        ),
    )?;
    let pid = init.pid();
    let host_if = spec.host_interface.clone();
    let rest = (|| -> io::Result<()> {
        let map = format!("0 {} {UIDS_PER_INSTANCE}\n", spec.uid_base);
        let proc_dir = PathBuf::from(format!("/proc/{pid}"));
        context("uid_map", fs::write(proc_dir.join("uid_map"), &map))?;
        context("gid_map", fs::write(proc_dir.join("gid_map"), &map))?;
        context("join the cgroup", spec.cgroup.add(pid as u32))?;
        context(
            "oom_score_adj",
            fs::write(proc_dir.join("oom_score_adj"), "-1000"),
        )?;
        context("open the gate", gate_w.write_all(b"g"))?;
        if let Some(net) = &spec.handoff.net {
            host_network(&host_if, &net.interface, pid as u32, spec.address)?;
        }
        context(
            "write the handoff",
            handoff_w.write_all(&spec.handoff.encode()),
        )
    })();
    drop(handoff_w);
    match rest {
        Ok(()) => Ok(Launched {
            init,
            status: status_r,
            go: go_w,
            partial: Vec::new(),
            early: Vec::new(),
        }),
        Err(e) => {
            // If init had already ended (a failed exec exits 127), say so: it is usually the cause.
            let ended_first = init.wait_exit(0).unwrap_or(false);
            let _ = init.signal(iso::SIGKILL);
            let status = init.wait();
            let _ = remove_host_link(&host_if);
            match (ended_first, status) {
                (true, Ok(st)) => Err(io::Error::new(
                    e.kind(),
                    format!("{e} (init had already ended: {st:?})"),
                )),
                _ => Err(e),
            }
        }
    }
}

/// Step 4: the veth pair, the gateway address on the host end, the route to the instance.
fn host_network(host: &str, peer: &str, pid: u32, address: [u8; 4]) -> io::Result<()> {
    let mut c = context("netlink socket", rtnl::Conn::open())?;
    c.request("create the veth pair", |s| {
        rtnl::new_veth(s, host, peer, pid)
    })?;
    let index = c.index_of(host)?;
    c.request("gateway address", |s| rtnl::add_addr(s, index, GATEWAY, 32))?;
    c.request("host end up", |s| rtnl::link_up(s, index))?;
    c.request("route to the instance", |s| {
        rtnl::add_host_route(s, index, address)
    })
}

/// Deletes the host end of an instance's veth pair, which deletes its peer and the route too. A missing link is not
/// an error, whether it was gone before the lookup or between the lookup and the delete: it went with the instance's
/// network namespace.
pub fn remove_host_link(host: &str) -> io::Result<()> {
    let mut c = rtnl::Conn::open()?;
    match c.find(host)? {
        None => Ok(()),
        Some(index) => c.delete(index, "delete the veth pair").map(|_| ()),
    }
}

/// Waits until `init` exits or `limit` passes; `true` once it has exited.
fn exited_within(init: &Child, limit: Duration) -> io::Result<bool> {
    let end = Instant::now() + limit;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let ms = left.as_millis().min(i32::MAX as u128) as i32;
        if init.wait_exit(ms)? {
            return Ok(true);
        }
        if left.is_zero() {
            return Ok(false);
        }
    }
}

/// Freezes the cgroup, SIGKILLs every process in it but init, and thaws it (decision 82). Freezing first means no
/// process can fork a new one between reading the list and the kills.
pub fn kill_all_but_init(init: u32, cg: &Cgroup) -> io::Result<()> {
    cg.set_frozen(true)?;
    let end = Instant::now() + INIT_AFTER_KILL;
    while !cg.frozen()? && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1));
    }
    for pid in cg.procs()? {
        if pid != init {
            // A process that ended meanwhile is no error.
            let _ = iso::kill(pid as i32, iso::SIGKILL);
        }
    }
    cg.set_frozen(false)
}

/// Stops an instance (wiki ARCH-Run-API-Format, `stop`; decision 82): SIGTERM to init, which forwards it to the
/// entry; after `grace`, SIGKILL to every process but init; after [`INIT_AFTER_KILL`], `cgroup.kill`. Returns once init
/// has exited (it is not reaped here).
pub fn stop(init: &Child, cg: &Cgroup, grace: Duration) -> io::Result<()> {
    if init.wait_exit(0)? {
        return Ok(());
    }
    let _ = init.signal(iso::SIGTERM);
    if exited_within(init, grace)? {
        return Ok(());
    }
    kill_all_but_init(init.pid() as u32, cg)?;
    if exited_within(init, INIT_AFTER_KILL)? {
        return Ok(());
    }
    cg.kill()?;
    while !init.wait_exit(-1)? {}
    Ok(())
}

/// The state directory's layout for one instance's logs: `<state>/logs/<id>/<start>.cxl` (wiki ARCH-Run-Log-Format).
pub fn log_path(state: &Path, id: &InstanceId, start: u32) -> PathBuf {
    state
        .join("logs")
        .join(crate::state::id_hex(id))
        .join(format!("{start}.cxl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_children_list_must_hold_exactly_one_pid() {
        assert_eq!(parse_children("4242 "), Some(4242));
        assert_eq!(parse_children("4242"), Some(4242));
        assert_eq!(parse_children(""), None);
        assert_eq!(parse_children("1 2 "), None);
        assert_eq!(parse_children("x"), None);
    }
}
