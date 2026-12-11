//! `arch-run`'s client commands (JAM-727 decisions 18, 103 and 109): `start`, `stop`, `restart`, `status`, `watch`
//! and `remove`, each one request on the runner's socket, with short human text as output.
//!
//! Every command takes `--socket <path>`. A secret's value is read from the file its `--secret NAME=/path` names, never
//! from an argument or an environment variable (decision 103). Stop graces are `--grace-ms`, required (decision 109).

use crate::api::{
    self, Event, EventKind, Exit, InstanceId, Message, Reply, Request, Secret, Side, StatusEntry,
    Volume,
};
use crate::flags::{Flags, Times};
use crate::state::{id_hex, parse_id};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;

/// The usage text of the client commands.
pub const USAGE: &str = concat!(
    "  arch-run start   --socket S --id <32 hex> --unit U --release R [--volume /host:/mount[:ro]]... ",
    "[--secret NAME=/file]...\n",
    "  arch-run stop    --socket S --id <32 hex> --grace-ms N\n",
    "  arch-run restart --socket S --id <32 hex> --grace-ms N\n",
    "  arch-run status  --socket S [--id <32 hex>]\n",
    "  arch-run watch   --socket S [--after N]\n",
    "  arch-run remove  --socket S --id <32 hex>"
);

/// The flags each command takes.
pub fn flags_of(command: &str) -> Option<&'static [(&'static str, Times)]> {
    Some(match command {
        "start" => &[
            ("socket", Times::Once),
            ("id", Times::Once),
            ("unit", Times::Once),
            ("release", Times::Once),
            ("volume", Times::Many),
            ("secret", Times::Many),
        ],
        "stop" | "restart" => &[
            ("socket", Times::Once),
            ("id", Times::Once),
            ("grace-ms", Times::Once),
        ],
        "status" => &[("socket", Times::Once), ("id", Times::Once)],
        "watch" => &[("socket", Times::Once), ("after", Times::Once)],
        "remove" => &[("socket", Times::Once), ("id", Times::Once)],
        _ => return None,
    })
}

fn id(f: &Flags) -> Result<InstanceId, String> {
    let v = f.required("id")?;
    parse_id(v)
        .filter(|i| *i != [0; 16])
        .ok_or_else(|| format!("--id {v:?} is not 32 lower-case hex digits naming a non-zero ID"))
}

/// `/host:/mount` or `/host:/mount:ro`. Paths can't hold `:` (wiki ARCH-Run-API-Format, "absolute path").
pub fn parse_volume(v: &str) -> Result<Volume, String> {
    let (rest, read_only) = match v.strip_suffix(":ro") {
        Some(r) => (r, true),
        None => (v, false),
    };
    let (host, mount) = rest
        .split_once(':')
        .ok_or_else(|| format!("--volume {v:?} is not /host:/mount[:ro]"))?;
    Ok(Volume {
        host: host.to_string(),
        mount: mount.to_string(),
        read_only,
    })
}

/// `NAME=/path`: the secret's value is the file's bytes.
pub fn parse_secret(
    s: &str,
    read: impl Fn(&Path) -> std::io::Result<Vec<u8>>,
) -> Result<Secret, String> {
    let (name, path) = s
        .split_once('=')
        .ok_or_else(|| format!("--secret {s:?} is not NAME=/path"))?;
    let value = read(Path::new(path)).map_err(|e| format!("--secret {name}: {path}: {e}"))?;
    Ok(Secret {
        name: name.to_string(),
        value,
    })
}

/// The request a command sends. `read` reads secret files (a parameter so tests need no files).
pub fn request(
    command: &str,
    f: &Flags,
    read: impl Fn(&Path) -> std::io::Result<Vec<u8>>,
) -> Result<Request, String> {
    let grace = |f: &Flags| -> Result<u32, String> {
        let v = f.required("grace-ms")?;
        v.parse::<u32>()
            .ok()
            .filter(|g| *g <= api::MAX_GRACE_MS)
            .ok_or_else(|| format!("--grace-ms {v:?} is not 0 to {}", api::MAX_GRACE_MS))
    };
    let r = match command {
        "start" => {
            let mut volumes = f
                .all("volume")
                .into_iter()
                .map(parse_volume)
                .collect::<Result<Vec<_>, _>>()?;
            volumes.sort_by(|a, b| a.mount.cmp(&b.mount));
            let mut secrets = f
                .all("secret")
                .into_iter()
                .map(|s| parse_secret(s, &read))
                .collect::<Result<Vec<_>, _>>()?;
            secrets.sort_by(|a, b| a.name.cmp(&b.name));
            Request::Start {
                id: id(f)?,
                unit: f.required("unit")?.to_string(),
                release: f.required("release")?.to_string(),
                volumes,
                secrets,
            }
        }
        "stop" => Request::Stop {
            id: id(f)?,
            grace_ms: grace(f)?,
        },
        "restart" => Request::Restart {
            id: id(f)?,
            grace_ms: grace(f)?,
        },
        "status" => Request::Status(match f.get("id") {
            None => None,
            Some(_) => Some(id(f)?),
        }),
        "watch" => Request::Watch {
            after: f.number("after", 0u64)?,
        },
        "remove" => Request::Remove { id: id(f)? },
        other => return Err(format!("unknown command {other}")),
    };
    // The runner refuses anything its own format refuses; say why here instead, naming the rule.
    api::encode(&Message::Request(r.clone())).map_err(|e| e.to_string())?;
    Ok(r)
}

fn exit_text(e: Exit) -> String {
    match e {
        Exit::None => "-".into(),
        Exit::Code(c) => format!("code {c}"),
        Exit::Signal(s) => format!("signal {s}"),
    }
}

fn address(a: [u8; 4]) -> String {
    a.map(|x| x.to_string()).join(".")
}

/// The status table: a header, then one row per instance.
pub fn table(entries: &[StatusEntry]) -> String {
    let mut rows = vec![
        [
            "ID", "UNIT", "RELEASE", "STATE", "PID", "EXIT", "RESTARTS", "OOM", "MEMORY", "CPU-US",
        ]
        .map(str::to_string),
    ];
    for e in entries {
        rows.push([
            id_hex(&e.id),
            e.unit.clone(),
            e.release.clone(),
            e.state.as_str().to_string(),
            e.pid.to_string(),
            exit_text(e.exit),
            e.restarts.to_string(),
            e.oom_kills.to_string(),
            e.memory_current.to_string(),
            e.cpu_usage_us.to_string(),
        ]);
    }
    let widths: Vec<usize> = (0..10)
        .map(|c| rows.iter().map(|r| r[c].len()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for r in rows {
        let line: Vec<String> = r
            .iter()
            .zip(&widths)
            .map(|(cell, w)| format!("{cell:<w$}"))
            .collect();
        out.push_str(line.join("  ").trim_end());
        out.push('\n');
    }
    out
}

/// One line for a watched event.
pub fn event_line(e: &Event) -> String {
    let what = match &e.kind {
        EventKind::Started { pid } => format!("started pid {pid}"),
        EventKind::Exited(x) => format!("exited {}", exit_text(*x)),
        EventKind::OomKilled { count } => format!("oom-killed count {count}"),
        EventKind::StartFailed { code, message } => format!("start-failed {code}: {message}"),
    };
    format!("{} {} {what}", e.seq, id_hex(&e.id))
}

/// The text for a reply, or the error text for an `error` reply.
pub fn reply_text(r: &Reply) -> Result<String, String> {
    match r {
        Reply::Ok(id) => Ok(format!("ok {}\n", id_hex(id))),
        Reply::Started {
            id,
            pid,
            first_uid,
            address: a,
        } => Ok(format!(
            "started {} pid {pid} first uid {first_uid} address {}\n",
            id_hex(id),
            address(*a)
        )),
        Reply::Status(entries) => Ok(table(entries)),
        Reply::Error { code, message } => Err(format!("{code}: {message}")),
    }
}

fn read_message(s: &mut UnixStream) -> Result<Option<Message>, String> {
    match api::read_frame(s).map_err(|e| format!("read: {e}"))? {
        Err(e) => Err(e.to_string()),
        Ok(None) => Ok(None),
        Ok(Some(body)) => api::decode(&body, Some(Side::Runner))
            .map(Some)
            .map_err(|e| e.to_string()),
    }
}

/// Sends one request and reads the reply (not for `watch`, whose replies never end).
pub fn exchange(socket: &Path, req: &Request) -> Result<Reply, String> {
    let mut s =
        UnixStream::connect(socket).map_err(|e| format!("--socket {}: {e}", socket.display()))?;
    let frame = api::encode(&Message::Request(req.clone())).map_err(|e| e.to_string())?;
    s.write_all(&frame).map_err(|e| format!("write: {e}"))?;
    match read_message(&mut s)? {
        Some(Message::Reply(r)) => Ok(r),
        Some(other) => Err(format!("expected a reply, read {other:?}")),
        None => Err("the runner closed the connection without a reply".into()),
    }
}

/// Runs one client command and prints its result. `Err` is the text to print on standard error.
pub fn run(command: &str, args: &[String]) -> Result<(), String> {
    let known = flags_of(command).ok_or_else(|| format!("unknown command {command}"))?;
    let f = Flags::parse(args, known)?;
    let socket = f.required("socket")?.to_string();
    let req = request(command, &f, |p| std::fs::read(p))?;
    let mut s = UnixStream::connect(&socket).map_err(|e| format!("--socket {socket}: {e}"))?;
    let frame = api::encode(&Message::Request(req.clone())).map_err(|e| e.to_string())?;
    s.write_all(&frame).map_err(|e| format!("write: {e}"))?;
    let out = std::io::stdout();
    loop {
        let Some(m) = read_message(&mut s)? else {
            return match req {
                Request::Watch { .. } => Ok(()),
                _ => Err("the runner closed the connection without a reply".into()),
            };
        };
        match m {
            Message::Reply(r) => {
                let text = reply_text(&r)?;
                print!("{text}");
                if !matches!(req, Request::Watch { .. }) {
                    return Ok(());
                }
            }
            Message::Event(e) => {
                let mut o = out.lock();
                let _ = writeln!(o, "{}", event_line(&e));
                let _ = o.flush();
            }
            Message::Gap { oldest } => {
                println!("gap: events before {oldest} are gone; read status");
            }
            Message::Request(_) => return Err("the runner sent a request".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::State;

    fn flags(command: &str, a: &str) -> Flags {
        let args: Vec<String> = a.split_whitespace().map(str::to_string).collect();
        Flags::parse(&args, flags_of(command).unwrap()).unwrap()
    }

    const ID: &str = "0102030405060708090a0b0c0d0e0f10";

    #[test]
    fn start_reads_volumes_and_secret_files_and_sorts_them() {
        let f = flags(
            "start",
            &format!(
                "--socket /s --id {ID} --unit orders --release 1 --volume /data/b:/var/b:ro --volume /data/a:/var/a \
                 --secret token=/etc/t --secret db=/etc/d"
            ),
        );
        let r = request("start", &f, |p| Ok(p.to_string_lossy().as_bytes().to_vec())).unwrap();
        let Request::Start {
            id,
            volumes,
            secrets,
            ..
        } = r
        else {
            panic!("{r:?}")
        };
        assert_eq!(id[0], 1);
        assert_eq!(volumes[0].mount, "/var/a");
        assert!(!volumes[0].read_only);
        assert_eq!(volumes[1].host, "/data/b");
        assert!(volumes[1].read_only);
        assert_eq!(secrets[0].name, "db");
        assert_eq!(secrets[0].value, b"/etc/d");
    }

    #[test]
    fn bad_input_is_refused_before_anything_is_sent() {
        let read = |_: &Path| Ok(vec![1]);
        for (cmd, a, want) in [
            (
                "stop",
                format!("--socket /s --id {ID}"),
                "--grace-ms is required",
            ),
            (
                "stop",
                format!("--socket /s --id {ID} --grace-ms 3600001"),
                "--grace-ms \"3600001\"",
            ),
            (
                "remove",
                "--socket /s --id ABC".into(),
                "is not 32 lower-case hex",
            ),
            (
                "remove",
                format!("--socket /s --id {}", "0".repeat(32)),
                "non-zero",
            ),
            (
                "start",
                format!("--socket /s --id {ID} --unit u --release 1 --volume /a"),
                "is not /host:/mount",
            ),
            (
                "start",
                format!("--socket /s --id {ID} --unit u --release 1 --secret x"),
                "is not NAME=/path",
            ),
            (
                "start",
                format!("--socket /s --id {ID} --unit u --release 1 --volume /a:/proc/x"),
                "bad-value",
            ),
        ] {
            let e = request(cmd, &flags(cmd, &a), read).unwrap_err();
            assert!(e.contains(want), "{cmd} {a}: {e:?} lacks {want:?}");
        }
        let e = request(
            "start",
            &flags(
                "start",
                &format!("--socket /s --id {ID} --unit u --release 1 --secret k=/nope"),
            ),
            |_| Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
        )
        .unwrap_err();
        assert!(e.starts_with("--secret k: /nope:"), "{e}");
    }

    #[test]
    fn status_prints_an_aligned_table() {
        let e = StatusEntry {
            id: [0xab; 16],
            unit: "orders".into(),
            release: "2026.12.11-1".into(),
            state: State::Running,
            pid: 4242,
            exit: Exit::None,
            restarts: 1,
            oom_kills: 0,
            memory_current: 1 << 20,
            cpu_usage_us: 1500,
        };
        let t = table(&[e]);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("ID "));
        assert!(lines[1].contains("orders  2026.12.11-1  running  4242"));
        assert_eq!(lines[0].find("UNIT"), lines[1].find("orders"));
    }

    #[test]
    fn a_request_goes_out_as_one_frame_and_the_reply_comes_back() {
        use std::os::unix::net::UnixListener;
        let path =
            std::env::temp_dir().join(format!("arch-run-client-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path).unwrap();
        let runner = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let body = api::read_frame(&mut c).unwrap().unwrap().unwrap();
            let got = api::decode(&body, Some(Side::Client)).unwrap();
            let reply = Message::Reply(Reply::Ok([3; 16]));
            c.write_all(&api::encode(&reply).unwrap()).unwrap();
            got
        });
        let req = Request::Remove { id: [3; 16] };
        assert_eq!(exchange(&path, &req).unwrap(), Reply::Ok([3; 16]));
        assert_eq!(runner.join().unwrap(), Message::Request(req));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn replies_and_events_read_as_one_line_each() {
        assert_eq!(
            reply_text(&Reply::Started {
                id: [1; 16],
                pid: 9,
                first_uid: 1_065_536,
                address: [10, 200, 0, 2]
            })
            .unwrap(),
            format!(
                "started {} pid 9 first uid 1065536 address 10.200.0.2\n",
                "01".repeat(16)
            )
        );
        assert_eq!(
            reply_text(&Reply::Error {
                code: "still-running".into(),
                message: "instance x is running".into()
            }),
            Err("still-running: instance x is running".into())
        );
        let e = Event {
            seq: 7,
            id: [2; 16],
            kind: EventKind::Exited(Exit::Signal(9)),
        };
        assert_eq!(
            event_line(&e),
            format!("7 {} exited signal 9", "02".repeat(16))
        );
    }
}
