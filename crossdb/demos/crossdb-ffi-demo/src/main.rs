//! `crossdb-ffi-demo`: DB 27's visual demo (JAM-754). CrossDB embedded through its C ABI.
//!
//! ```text
//! crossdb-ffi-demo                 scenes 1 to 4
//! crossdb-ffi-demo --scene <n>     one scene; scene 5 runs the C and C# conformance drivers (needs cargo, a C
//!                                  compiler and .NET)
//! crossdb-ffi-demo shell [<dir>]   the interactive shell over a data directory (default: a fresh temporary one)
//! ```
//!
//! Every scene ends with "behaved as it should"; the demo exits 1 otherwise.

#![forbid(unsafe_code)]

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crossdb::abi::{
    CROSSDB_IN_USE, CROSSDB_LANG_COMMAND, CROSSDB_LANG_CROSSQL, CROSSDB_OK, CROSSDB_PANIC,
    CROSSDB_POISONED, CROSSDB_VERSION_MISMATCH,
};
use crossdb_ffi_demo::{Conn, Db, Param, ROUND_TRIP, abi_version, status_name, table};

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("crossdb-ffi-demo-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// Collects a scene's checks; prints each line as it goes.
struct Scene {
    ok: bool,
}

impl Scene {
    fn new(n: u32, title: &str) -> Scene {
        println!("== Scene {n}: {title}");
        Scene { ok: true }
    }

    fn say(&self, line: impl AsRef<str>) {
        println!("   {}", line.as_ref());
    }

    fn check(&mut self, what: &str, ok: bool) {
        println!("   [{}] {what}", if ok { "ok" } else { "FAILED" });
        self.ok &= ok;
    }

    fn end(self) -> bool {
        println!(
            "   {}\n",
            if self.ok {
                "behaved as it should"
            } else {
                "DID NOT behave as it should"
            }
        );
        self.ok
    }
}

fn scene_1() -> bool {
    let mut s = Scene::new(
        1,
        "the handshake: version 1.1, and a caller built for another version is refused",
    );
    let (major, minor) = abi_version();
    s.say(format!("crossdb_abi_version() = {major}.{minor}"));
    s.check("the library is C ABI 1.1", (major, minor) == (1, 1));
    let dir = scratch("handshake");
    for (maj, min) in [(2u16, 0u16), (1, 2)] {
        match Db::open_as(&dir, maj, min) {
            Ok(db) => {
                let _ = db.close();
                s.check(&format!("a {maj}.{min} caller is refused"), false);
            }
            Err(f) => {
                s.say(format!("open as {maj}.{min} -> {}", f.line()));
                s.check(
                    &format!("a {maj}.{min} caller gets CROSSDB_VERSION_MISMATCH"),
                    f.status == CROSSDB_VERSION_MISMATCH && f.code == "AbiVersionMismatch",
                );
            }
        }
    }
    for min in [0u16, 1] {
        match Db::open_as(&dir, 1, min) {
            Ok(db) => {
                s.say(format!("open as 1.{min} -> CROSSDB_OK"));
                s.check(
                    &format!("a 1.{min} caller opens and closes"),
                    db.close().is_ok(),
                );
            }
            Err(f) => s.check(&format!("a 1.{min} caller opens: {}", f.line()), false),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    s.end()
}

/// The second process of scene 2: opens `dir` and prints one line with what came back.
fn child_open(dir: &Path) -> ExitCode {
    match Db::open(dir) {
        Ok(db) => {
            println!("CROSSDB_OK");
            let _ = db.close();
        }
        Err(f) => println!(
            "{} (holder: pid {}, started {})",
            f.line(),
            f.field("pid").unwrap_or("?"),
            f.field("started").unwrap_or("?")
        ),
    }
    ExitCode::SUCCESS
}

fn run_child(dir: &Path) -> String {
    let out = Command::new(std::env::current_exe().expect("this program"))
        .arg("child-open")
        .arg(dir)
        .output()
        .expect("the second process runs");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn scene_2() -> bool {
    let mut s = Scene::new(
        2,
        "a second process is refused while this one holds the directory",
    );
    let dir = scratch("in-use");
    let db = match Db::open(&dir) {
        Ok(db) => db,
        Err(f) => {
            s.check(&format!("open: {}", f.line()), false);
            return s.end();
        }
    };
    s.say(format!(
        "this process (pid {}) opened {}",
        std::process::id(),
        dir.display()
    ));
    let line = run_child(&dir);
    s.say(format!("second process -> {line}"));
    s.check(
        "it gets CROSSDB_IN_USE naming this process as the holder",
        line.starts_with(status_name(CROSSDB_IN_USE))
            && line.contains(&format!("pid {}", std::process::id())),
    );
    s.check("this process closes", db.close().is_ok());
    let line = run_child(&dir);
    s.say(format!("after close, second process -> {line}"));
    s.check(
        "then the second process opens it",
        line == status_name(CROSSDB_OK),
    );
    let _ = std::fs::remove_dir_all(&dir);
    s.end()
}

fn scene_3() -> bool {
    let mut s = Scene::new(3, "every DB 23 type round-trips through `roundtrip $1`");
    let dir = scratch("types");
    let (db, conn) = match Db::open(&dir).and_then(|db| db.connect().map(|c| (db, c))) {
        Ok(x) => x,
        Err(f) => {
            s.check(&format!("open: {}", f.line()), false);
            return s.end();
        }
    };
    let mut all = true;
    for (ty, text) in ROUND_TRIP {
        let p = match Param::new(ty, text) {
            Ok(p) => p,
            Err(e) => {
                s.check(&format!("{ty}: {e}"), false);
                all = false;
                continue;
            }
        };
        let how = if p.by_text() {
            "bind_text"
        } else {
            "bind     "
        };
        // The expected text is DB 23's canonical text of the value.
        let expected = crossdb_types::value::Value::parse(&p.ty, text).map(|v| v.to_text());
        match conn.run(CROSSDB_LANG_COMMAND, "roundtrip $1", &[p]) {
            Ok(b) => {
                let got = b
                    .first()
                    .and_then(|b| b.rows.first())
                    .and_then(|r| r[0].clone());
                let col = b
                    .first()
                    .map(|b| b.columns[0].1.clone())
                    .unwrap_or_default();
                let ok = matches!(&expected, Ok(e) if got.as_deref() == Some(e.as_str()));
                all &= ok;
                s.say(format!(
                    "{} {how} {ty:<26} -> {col:<26} {}",
                    if ok { "ok" } else { "!!" },
                    got.unwrap_or_else(|| "NULL".into())
                ));
            }
            Err(f) => {
                all = false;
                s.say(format!("!! {how} {ty:<26} -> {}", f.line()));
            }
        }
    }
    s.check(
        &format!("all {} values came back equal", ROUND_TRIP.len()),
        all,
    );
    match conn.run(CROSSDB_LANG_COMMAND, "kinds", &[]) {
        Ok(b) => {
            for line in table(&b, 40) {
                s.say(line);
            }
            s.check(
                "`kinds` returns the graph and document kinds",
                b.iter().map(|b| b.rows.len()).sum::<usize>() == 2,
            );
        }
        Err(f) => s.check(&format!("kinds: {}", f.line()), false),
    }
    s.check(
        "disconnect and close",
        conn.disconnect().is_ok() && db.close().is_ok(),
    );
    let _ = std::fs::remove_dir_all(&dir);
    s.end()
}

fn scene_4() -> bool {
    let mut s = Scene::new(
        4,
        "a panic poisons one connection; another keeps working; `panic shared` poisons the database",
    );
    let dir = scratch("panic");
    let (db, c1, c2) = match Db::open(&dir).and_then(|db| {
        let c1 = db.connect()?;
        let c2 = db.connect()?;
        Ok((db, c1, c2))
    }) {
        Ok(x) => x,
        Err(f) => {
            s.check(&format!("open: {}", f.line()), false);
            return s.end();
        }
    };
    let r = c1.run(CROSSDB_LANG_COMMAND, "panic", &[]);
    if let Err(f) = &r {
        s.say(format!("c1: panic        -> {}", f.line()));
    }
    s.check(
        "c1's panic is caught: CROSSDB_PANIC",
        matches!(&r, Err(f) if f.status == CROSSDB_PANIC),
    );
    let r = c1.run(CROSSDB_LANG_COMMAND, "generate 1", &[]);
    if let Err(f) = &r {
        s.say(format!("c1: generate 1   -> {}", f.line()));
    }
    s.check(
        "c1 is poisoned",
        matches!(&r, Err(f) if f.status == CROSSDB_POISONED && f.code == "ConnectionPoisoned"),
    );
    match c2.run(CROSSDB_LANG_COMMAND, "generate 3", &[]) {
        Ok(b) => {
            s.say("c2: generate 3   ->");
            for line in table(&b, 40) {
                s.say(format!("  {line}"));
            }
            s.check(
                "c2 still works",
                b.iter().map(|b| b.rows.len()).sum::<usize>() == 3,
            );
        }
        Err(f) => s.check(&format!("c2 still works: {}", f.line()), false),
    }
    let r = c2.run(CROSSDB_LANG_COMMAND, "panic shared", &[]);
    if let Err(f) = &r {
        s.say(format!("c2: panic shared -> {}", f.line()));
    }
    s.check(
        "a panic in shared code poisons the database",
        matches!(&r, Err(f) if f.code == "DatabasePoisoned"),
    );
    let r = db.connect();
    if let Err(f) = &r {
        s.say(format!("connect          -> {}", f.line()));
    }
    s.check(
        "no new connection",
        matches!(&r, Err(f) if f.status == CROSSDB_POISONED),
    );
    match db.metrics() {
        Ok(m) => s.say(format!("metrics: {m}")),
        Err(f) => s.check(&format!("metrics: {}", f.line()), false),
    }
    s.check(
        "disconnect and close still work",
        c1.disconnect().is_ok() && c2.disconnect().is_ok() && db.close().is_ok(),
    );
    let reopened = Db::open(&dir).and_then(|db| db.close());
    s.check("the directory opens again (recovery)", reopened.is_ok());
    let _ = std::fs::remove_dir_all(&dir);
    s.end()
}

/// The repo root: the first ancestor of the working directory holding `Crossdock.slnx`.
fn repo_root() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    cwd.ancestors()
        .find(|d| d.join("Crossdock.slnx").exists())
        .map(Path::to_path_buf)
}

fn run_shown(s: &mut Scene, what: &str, dir: &Path, program: &str, args: &[&str], ok_marker: &str) {
    s.say(format!("$ {program} {}", args.join(" ")));
    match Command::new(program).args(args).current_dir(dir).output() {
        Ok(out) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            for line in text.lines().filter(|l| {
                l.contains("crossdb-abi-conformance:")
                    || l.contains("test result")
                    || l.contains("Passed!")
                    || l.contains("Failed!")
                    || l.contains("error")
            }) {
                s.say(format!("  {}", line.trim()));
            }
            s.check(what, out.status.success() && text.contains(ok_marker));
        }
        Err(e) => s.check(&format!("{what}: {program} did not start: {e}"), false),
    }
}

fn scene_5() -> bool {
    let mut s = Scene::new(
        5,
        "the conformance cases pass from C and from C#, in both modes",
    );
    let Some(root) = repo_root() else {
        s.check("run from inside the repo", false);
        return s.end();
    };
    let crossdb = root.join("crossdb");
    run_shown(
        &mut s,
        "the C driver (C11, strict warnings) matches every case",
        &crossdb,
        "cargo",
        &[
            "test",
            "-q",
            "-p",
            "crossdb-abi-conformance",
            "--locked",
            "--test",
            "c_driver",
            "--",
            "--nocapture",
        ],
        "test result: ok",
    );
    run_shown(
        &mut s,
        "the C# driver matches every case",
        &root,
        "dotnet",
        &[
            "test",
            "tests/Crossdock.CrossDb.Native.Tests",
            "--filter",
            "Toolchain=Rust",
        ],
        "Passed!",
    );
    s.end()
}

const HELP: &str = "\
commands:
  roundtrip <TYPE> <text>   bind one typed value and read it back (e.g. roundtrip INT128 -5)
  cmd <command line>        run a built-in command: generate <n> [<batch>], kinds, large <bytes>, panic,
                            panic shared, sleep <ms>
  sql <CrossQL>             run one CrossQL statement
  conn <name>               switch to a connection, connecting the first time (start: main)
  status                    the connections, their state, and the metrics line
  help                      this list
  quit                      disconnect, close and leave";

fn shell(dir: Option<PathBuf>) -> ExitCode {
    let temporary = dir.is_none();
    let dir = dir.unwrap_or_else(|| scratch("shell"));
    let db = match Db::open(&dir) {
        Ok(db) => db,
        Err(f) => {
            eprintln!("open {}: {}", dir.display(), f.line());
            return ExitCode::FAILURE;
        }
    };
    let (major, minor) = abi_version();
    println!(
        "crossdb-ffi-demo shell: C ABI {major}.{minor}, data directory {}",
        dir.display()
    );
    println!("type `help` for the commands");
    let mut conns: Vec<(String, Conn, String)> = Vec::new();
    let mut current = "main".to_string();
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    loop {
        print!("{current}> ");
        let _ = std::io::stdout().flush();
        let Some(Ok(line)) = lines.next() else { break };
        let line = line.trim();
        if !line.is_empty() && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            println!("{line}");
        }
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        if word == "quit" || word == "exit" {
            break;
        }
        match word {
            "" => continue,
            "help" => {
                println!("{HELP}");
                continue;
            }
            "conn" if !rest.is_empty() => {
                current = rest.to_string();
                continue;
            }
            "status" => {
                for (name, _, state) in &conns {
                    println!("  connection {name}: {state}");
                }
                match db.metrics() {
                    Ok(m) => println!("  metrics: {m}"),
                    Err(f) => println!("  metrics: {}", f.line()),
                }
                continue;
            }
            _ => {}
        }
        if !conns.iter().any(|(n, _, _)| *n == current) {
            match db.connect() {
                Ok(c) => conns.push((current.clone(), c, "open".into())),
                Err(f) => {
                    println!("connect {current}: {}", f.line());
                    continue;
                }
            }
        }
        let entry = conns
            .iter_mut()
            .find(|(n, _, _)| *n == current)
            .expect("connected above");
        let result = match word {
            "roundtrip" => match rest.rsplit_once(' ') {
                Some((ty, text)) => match Param::new(ty, text) {
                    Ok(p) => entry.1.run(CROSSDB_LANG_COMMAND, "roundtrip $1", &[p]),
                    Err(e) => {
                        println!("{e}");
                        continue;
                    }
                },
                None => {
                    println!("usage: roundtrip <TYPE> <text>");
                    continue;
                }
            },
            "cmd" => entry.1.run(CROSSDB_LANG_COMMAND, rest, &[]),
            "sql" => entry.1.run(CROSSDB_LANG_CROSSQL, rest, &[]),
            _ => {
                println!("unknown command `{word}`; type `help`");
                continue;
            }
        };
        match result {
            Ok(b) => {
                for l in table(&b, 60) {
                    println!("{l}");
                }
            }
            Err(f) => {
                if f.code.ends_with("Poisoned") || f.status == CROSSDB_PANIC {
                    entry.2 = format!("poisoned ({})", f.code);
                }
                println!("{}", f.line());
            }
        }
    }
    let mut ok = true;
    for (name, c, _) in conns {
        if let Err(f) = c.disconnect() {
            println!("disconnect {name}: {}", f.line());
            ok = false;
        }
    }
    if let Err(f) = db.close() {
        println!("close: {}", f.line());
        ok = false;
    }
    if temporary {
        let _ = std::fs::remove_dir_all(&dir);
    }
    println!("closed");
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let ok = match args.as_slice() {
        [] => [scene_1(), scene_2(), scene_3(), scene_4()]
            .iter()
            .all(|&b| b),
        ["--scene", n] => match *n {
            "1" => scene_1(),
            "2" => scene_2(),
            "3" => scene_3(),
            "4" => scene_4(),
            "5" => scene_5(),
            _ => {
                eprintln!("scenes are 1 to 5");
                return ExitCode::from(2);
            }
        },
        ["shell"] => return shell(None),
        ["shell", dir] => return shell(Some(PathBuf::from(dir))),
        ["child-open", dir] => return child_open(Path::new(dir)),
        _ => {
            eprintln!("usage: crossdb-ffi-demo [--scene <1-5>] | shell [<dir>]");
            return ExitCode::from(2);
        }
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
