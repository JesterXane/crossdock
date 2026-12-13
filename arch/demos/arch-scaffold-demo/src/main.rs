//! The ARCH 5 visual demo (JAM-672, decision 11): the golden-path service template and the rule test kit.
//!
//! ```text
//! cd arch && cargo run -q -p arch-scaffold-demo -- [all | --scene N]
//! ```
//!
//! 1. `arch-scaffold new foo` creates the service, its contract package and its tests.
//! 2. `cargo build` and `cargo test` in `arch/` pass with no edits; the service's rule tests and contract tests are
//!    named.
//! 3. A non-key determinant added to `foo.cxs` fails the service's normalization test (rule 5), at its line.
//! 4. `arch-scaffold drift foo` lists the differences of an outdated service, file by file.
//! 5. The service runs and answers `GET /foo/v1/items/{id}` over HTTP, with a problem details 404 for a missing item.
//!
//! Every scene works on a copy of the repository in the system's temporary folder (`arch-scaffold-demo/repo`), so the
//! repository itself is never changed. Scene 1 makes a fresh copy; the other scenes reuse it, or make it first when it
//! does not hold `foo` yet. The copy is kept after the demo so it can be tried by hand. Cargo builds into
//! `arch-scaffold-demo/target` next to it, and the copy keeps each file's modification time, so a second run reuses
//! the first run's build. A scene exits 0 only when every tool did what the scene expects, so the recording's exit
//! code proves the demo. Scene 1 runs `dotnet` (the scaffolder writes the C# surface snapshot).
#![forbid(unsafe_code)]

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SCENES: usize = 5;

/// The service every scene works on.
const NAME: &str = "foo";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let scenes: Vec<usize> = match args.as_slice() {
        [] => (1..=SCENES).collect(),
        [all] if all == "all" => (1..=SCENES).collect(),
        [flag, n] if flag == "--scene" => match n.parse::<usize>() {
            Ok(n) if (1..=SCENES).contains(&n) => vec![n],
            _ => usage(),
        },
        _ => usage(),
    };
    let mut ok = true;
    for n in scenes {
        let passed = scene(n);
        if !passed {
            println!("\x1b[31mscene {n} did not behave as expected\x1b[0m");
        }
        ok &= passed;
    }
    std::process::exit(if ok { 0 } else { 1 });
}

fn usage() -> ! {
    eprintln!("usage: arch-scaffold-demo [all | --scene 1..{SCENES}]");
    std::process::exit(2);
}

fn scene(n: usize) -> bool {
    match n {
        1 => scaffold(),
        2 => with_copy(build_and_test),
        3 => with_copy(normalization),
        4 => with_copy(drift),
        _ => with_copy(serve),
    }
}

/// The repository root.
fn repo() -> PathBuf {
    crossdb_policy::workspace::normalize(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
}

/// The demo's folder in the system's temporary folder: the copy (`repo`) and its build output (`target`).
fn home() -> PathBuf {
    std::env::temp_dir().join("arch-scaffold-demo")
}

fn copy_root() -> PathBuf {
    home().join("repo")
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn title(t: &str) {
    println!("\n\x1b[1m== {t}\x1b[0m");
}

fn note(t: &str) {
    println!("\x1b[2m{t}\x1b[0m");
}

fn good(t: &str) {
    println!("\x1b[32m{t}\x1b[0m");
}

/// Runs `f` on the copy, making the copy and scaffolding `foo` first if no earlier scene did.
fn with_copy(f: fn(&Path) -> bool) -> bool {
    let root = copy_root();
    if !root
        .join("arch/services")
        .join(NAME)
        .join("service.cxd")
        .is_file()
    {
        note("(no scaffolded copy yet: making one, as scene 1 does)");
        if !make_copy() || run_scaffold(&root, false) != 0 {
            return false;
        }
    }
    f(&root)
}

// ---------------------------------------------------------------------------------------------------------------------
// Scene 1

fn scaffold() -> bool {
    title("Scene 1: one command creates a service on the golden path");
    note(&format!(
        "A fresh copy of the repository in {} (the repository itself is never changed).",
        s(&copy_root())
    ));
    if !make_copy() {
        return false;
    }
    let root = copy_root();
    if run_scaffold(&root, true) != 0 {
        return false;
    }
    println!();
    note("The service's folder:");
    let mut files = Vec::new();
    list(&root.join("arch/services").join(NAME), &mut files);
    for f in &files {
        println!(
            "  {}",
            crossdb_policy::workspace::relative(&root, &crossdb_policy::workspace::normalize(f))
        );
    }
    println!();
    note(
        "Its descriptor, up to its run: section (arch-fitness checks it; the chassis checks it again at startup):",
    );
    let cxd = read(&root.join("arch/services").join(NAME).join("service.cxd"));
    for l in cxd
        .lines()
        .filter(|l| !l.starts_with('#'))
        .take_while(|l| *l != "run:")
    {
        println!("  {l}");
    }
    let ok = files.len() == 9;
    if ok {
        good("ok: 9 service files, plus contracts/foo.cxi and its generated C# and Rust packages.");
    }
    ok
}

/// Runs `arch-scaffold new foo` on `root`, printing its output when `show` is set.
fn run_scaffold(root: &Path, show: bool) -> i32 {
    let args = vec![
        "new".to_string(),
        NAME.to_string(),
        "--root".to_string(),
        s(root),
    ];
    if show {
        note(&format!("$ arch-scaffold new {NAME} --root <copy>"));
        arch_scaffold::cli::run(&args, &mut std::io::stdout(), &mut std::io::stderr())
    } else {
        arch_scaffold::cli::run(&args, &mut std::io::sink(), &mut std::io::stderr())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Scene 2

fn build_and_test(root: &Path) -> bool {
    title("Scene 2: `cargo build` and `cargo test` in arch/ pass with no edits");
    let arch = root.join("arch");
    if !cargo(
        &arch,
        &["build", "--workspace", "--all-targets", "--locked", "-q"],
    ) {
        return false;
    }
    good("ok: the workspace builds, warnings as errors.");
    note("The whole workspace's tests (CI runs the same on a fresh scaffold):");
    let Some(out) = cargo_output(&arch, &["test", "--workspace", "--locked", "-q"]) else {
        return false;
    };
    let (mut binaries, mut passed) = (0, 0);
    for l in out.lines().filter(|l| l.starts_with("test result:")) {
        binaries += 1;
        passed += l
            .split_whitespace()
            .nth(3)
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0);
    }
    good(&format!(
        "ok: {passed} tests passed in {binaries} test binaries, 0 failed."
    ));
    println!();
    note("The scaffolded service's own tests, by name:");
    let Some(out) = cargo_output(&arch, &["test", "-p", NAME, "--locked"]) else {
        return false;
    };
    let mut names = Vec::new();
    for l in out.lines() {
        if l.starts_with("test ") && !l.starts_with("test result") {
            println!("  {l}");
            names.push(l.to_string());
        }
    }
    let wanted = [
        "rule_1_boundaries",
        "rule_5_normalization",
        "rule_5_query_plans",
        "rule_6_no_database_code",
        "the_provider_meets_every_consumer_expectation",
        "the_event_carries_the_created_item",
    ];
    let ok = wanted
        .iter()
        .all(|w| names.iter().any(|n| *n == format!("test {w} ... ok")));
    if ok {
        good(
            "ok: the rule tests (rules 1, 5 and 6, and query plans) and the consumer contract tests pass.",
        );
    }
    ok
}

// ---------------------------------------------------------------------------------------------------------------------
// Scene 3

/// The schema line scene 3 extends, and what it adds: `brand_id` determines `brand_name`, but `brand_id` is not a key
/// of `items`, so the table is not in BCNF.
pub const SCHEMA_LINE: &str = "  name  text\n";
pub const BREAK: &str =
    "  name  text\n  brand_id    text\n  brand_name  text\n\n  fd brand_id -> brand_name\n";

fn normalization(root: &Path) -> bool {
    title("Scene 3: a normalization break fails the service's rule test");
    let cxs = root
        .join("arch/services")
        .join(NAME)
        .join(format!("{NAME}.cxs"));
    let before = read(&cxs);
    if !before.contains(SCHEMA_LINE) {
        println!("{} has no line {SCHEMA_LINE:?}", s(&cxs));
        return false;
    }
    write(&cxs, &before.replacen(SCHEMA_LINE, BREAK, 1));
    note("Added to arch/services/foo/foo.cxs, in table items:");
    for l in BREAK.lines().skip(1) {
        println!("  \x1b[32m+{l}\x1b[0m");
    }
    let arch = root.join("arch");
    let out = cargo_output_any(
        &arch,
        &[
            "test",
            "-p",
            NAME,
            "--locked",
            "--test",
            "rules",
            "normalization",
        ],
    );
    write(&cxs, &before);
    let Some((ok, out)) = out else {
        return false;
    };
    let located: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("error[not-bcnf]"))
        .collect();
    for l in &located {
        println!("  \x1b[31m{}\x1b[0m", l.trim());
    }
    for l in out
        .lines()
        .filter(|l| l.starts_with("test ") && l.contains("normalization"))
    {
        println!("  {l}");
    }
    note("(foo.cxs restored)");
    let refused = !ok && located.iter().any(|l| l.contains("foo.cxs:14:3"));
    if refused {
        good("ok: the test fails at foo.cxs:14:3 with rule 5's not-bcnf.");
    }
    refused
}

// ---------------------------------------------------------------------------------------------------------------------
// Scene 4

/// What makes the service outdated in scene 4: its contract test is as an older template (service/0) left it,
/// without the event test, and its sample item was renamed by hand.
pub fn make_outdated(root: &Path) {
    let dir = root.join("arch/services").join(NAME);
    let contract = dir.join("tests/contract.rs");
    let text = read(&contract);
    let mut old = text.replacen(
        &format!("{}1 ", arch_scaffold::MARKER),
        &format!("{}0 ", arch_scaffold::MARKER),
        1,
    );
    if let Some(at) = old.rfind("\n#[test]") {
        old.truncate(at + 1);
    }
    write(&contract, &old);
    let lib = dir.join("src/lib.rs");
    write(
        &lib,
        &read(&lib).replacen("\"Sample item 1\"", "\"The first item\"", 1),
    );
}

fn drift(root: &Path) -> bool {
    title("Scene 4: the drift report of an outdated service");
    let dir = root.join("arch/services").join(NAME);
    let saved: Vec<(PathBuf, String)> = ["tests/contract.rs", "src/lib.rs"]
        .iter()
        .map(|f| (dir.join(f), read(&dir.join(f))))
        .collect();
    make_outdated(root);
    note(
        "Made outdated: tests/contract.rs is as an older template (service/0) left it, without its last test, and the \
         sample item in src/lib.rs was renamed by hand.",
    );
    note(&format!("$ arch-scaffold drift {NAME} --root <copy>"));
    let code = arch_scaffold::cli::run(
        &[
            "drift".to_string(),
            NAME.to_string(),
            "--root".to_string(),
            s(root),
        ],
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    for (p, text) in &saved {
        write(p, text);
    }
    note(&format!("(exit code {code}; both files restored)"));
    let ok = code == 1;
    if ok {
        good("ok: drift found 2 differing files and exited 1.");
    }
    ok
}

// ---------------------------------------------------------------------------------------------------------------------
// Scene 5

fn serve(root: &Path) -> bool {
    title("Scene 5: the service answers over HTTP");
    let arch = root.join("arch");
    if !cargo(&arch, &["build", "-p", NAME, "--locked", "-q"]) {
        return false;
    }
    let addr = match free_addr() {
        Ok(a) => a,
        Err(e) => {
            println!("cannot find a free port: {e}");
            return false;
        }
    };
    note(&format!(
        "$ CROSSDOCK_LISTEN={addr} target/debug/{NAME}     (the descriptor's port is 8080; the demo picks a free one)"
    ));
    let mut child = match Command::new(home().join("target/debug").join(NAME))
        .env("CROSSDOCK_LISTEN", addr.to_string())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            println!("cannot start {NAME}: {e}");
            return false;
        }
    };
    let ok = requests(addr);
    stop(&mut child);
    ok
}

fn requests(addr: SocketAddr) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok((200, _)) = get(addr, "/health/ready") {
            break;
        }
        if Instant::now() > deadline {
            println!("{NAME} was not ready within 20 s");
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut ok = true;
    for (path, want) in [
        (format!("/{NAME}/v1/items/sample-1"), 200),
        (format!("/{NAME}/v1/items/nope"), 404),
    ] {
        println!();
        note(&format!("> GET {path} HTTP/1.1"));
        match get(addr, &path) {
            Ok((status, text)) => {
                for l in text.lines() {
                    println!("  {l}");
                }
                ok &= status == want;
            }
            Err(e) => {
                println!("  request failed: {e}");
                ok = false;
            }
        }
    }
    if ok {
        println!();
        good(
            "ok: 200 with the item as JSON, and 404 with the problem type foo-item-missing from problems.cxp.",
        );
    }
    ok
}

/// Sends `GET path` over HTTP/1.1 with `Connection: close`, and returns the status and the whole response as text.
/// The response is read up to the end of its `content-length` body rather than to end-of-file: the server's lingering
/// close does not half-close first, so end-of-file comes 2 s late (JAM-1076).
fn get(addr: SocketAddr, path: &str) -> std::io::Result<(u16, String)> {
    let mut c = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    c.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        c,
        "GET {path} HTTP/1.1\r\nhost: {NAME}\r\nconnection: close\r\n\r\n"
    )?;
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(end) = complete(&bytes) {
            bytes.truncate(end);
            break;
        }
        let n = c.read(&mut buf)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Ok((status, text))
}

/// The length of the whole response in `bytes` once its head and its `content-length` body have arrived. The demo's
/// own service always sends `content-length` (ARCH 4's chassis does for every JSON and problem response).
fn complete(bytes: &[u8]) -> Option<usize> {
    let head_end = bytes.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&bytes[..head_end]).to_ascii_lowercase();
    let len: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))?
        .trim()
        .parse()
        .ok()?;
    (bytes.len() >= head_end + len).then_some(head_end + len)
}

fn free_addr() -> std::io::Result<SocketAddr> {
    TcpListener::bind("127.0.0.1:0")?.local_addr()
}

/// Stops the service. `Child::kill` sends SIGKILL on Unix; the demo needs no graceful drain here (ARCH 4's demo shows
/// it).
fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
    note(&format!("({NAME} stopped)"));
}

// ---------------------------------------------------------------------------------------------------------------------
// The copy

/// Makes a fresh copy of the repository at [`copy_root`].
fn make_copy() -> bool {
    let to = copy_root();
    let _ = fs::remove_dir_all(&to);
    match copy_dir(&repo(), &to) {
        Ok(()) => true,
        Err(e) => {
            println!("cannot copy the repository to {}: {e}", s(&to));
            false
        }
    }
}

/// Folders the copy leaves out: Git's data, build output and test results, and the proofs' media (Git LFS files
/// nothing here reads).
fn skipped(rel: &str, name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | "bin" | "obj" | "TestResults" | "CoverageReport"
    ) || rel == "docs/proof/media"
}

/// Copies `from` to `to`, keeping each file's modification time so cargo can reuse an earlier build of the copy.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    let root = from.to_path_buf();
    let mut stack = vec![from.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rel_dir = crossdb_policy::workspace::relative(&root, &dir);
        fs::create_dir_all(to.join(&rel_dir))?;
        for e in fs::read_dir(&dir)? {
            let e = e?;
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let rel = crossdb_policy::workspace::relative(&root, &p);
            let kind = e.file_type()?;
            if kind.is_dir() {
                if !skipped(&rel, &name) {
                    stack.push(p);
                }
            } else if kind.is_file() {
                let dest = to.join(&rel);
                fs::copy(&p, &dest)?;
                let modified = fs::metadata(&p)?.modified()?;
                fs::File::options()
                    .write(true)
                    .open(&dest)?
                    .set_modified(modified)?;
            }
        }
    }
    Ok(())
}

fn list(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            if e.file_name() != "target" {
                list(&p, out);
            }
        } else {
            out.push(p);
        }
    }
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_else(|e| panic!("read {}: {e}", s(p)))
}

fn write(p: &Path, text: &str) {
    fs::write(p, text).unwrap_or_else(|e| panic!("write {}: {e}", s(p)));
}

// ---------------------------------------------------------------------------------------------------------------------
// Cargo

fn cargo_command(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    c.args(args)
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", home().join("target"))
        .env("CARGO_TERM_COLOR", "never");
    c
}

/// Runs cargo in `dir`, showing the command; its own output goes to the terminal.
fn cargo(dir: &Path, args: &[&str]) -> bool {
    note(&format!("$ cargo {}", args.join(" ")));
    cargo_command(dir, args).status().is_ok_and(|s| s.success())
}

/// Runs cargo in `dir`, showing the command, and returns its standard output if it succeeded. On a failure it prints
/// the output.
fn cargo_output(dir: &Path, args: &[&str]) -> Option<String> {
    let (ok, out) = cargo_output_any(dir, args)?;
    if !ok {
        println!("{out}");
        return None;
    }
    Some(out)
}

/// Runs cargo in `dir`, showing the command, and returns whether it succeeded and its standard output and error.
fn cargo_output_any(dir: &Path, args: &[&str]) -> Option<(bool, String)> {
    note(&format!("$ cargo {}", args.join(" ")));
    match cargo_command(dir, args).stderr(Stdio::piped()).output() {
        Ok(o) => Some((
            o.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        )),
        Err(e) => {
            println!("cannot run cargo: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder holding `foo` rendered from the template at its repository paths.
    fn rendered() -> crossdb_policy::scratch::Scratch {
        let c = crossdb_policy::scratch::Scratch::empty("scaffold-demo-test").unwrap();
        let p = arch_scaffold::Params {
            name: NAME.into(),
            context: "Foo".into(),
            owner: "crossdock-core".into(),
            tier: 3,
            port: 8080,
        };
        for (path, text) in arch_scaffold::render(&p).unwrap() {
            c.write(&path, &text);
        }
        c
    }

    /// Scene 3's edit is refused by the kit at line 14, column 3; the template as rendered passes.
    #[test]
    fn scene_3_break_fails_rule_5_at_its_line() {
        let c = rendered();
        let dir = c.path("arch/services/foo");
        assert_eq!(arch_rulekit::check_normalization(&dir), Ok(1));
        let cxs = dir.join("foo.cxs");
        write(&cxs, &read(&cxs).replacen(SCHEMA_LINE, BREAK, 1));
        let e = arch_rulekit::check_normalization(&dir).unwrap_err();
        assert!(e.contains("foo.cxs:14:3: error[not-bcnf]"), "{e}");
    }

    /// Scene 4's outdated service differs in exactly the two files it edits, one of them from template service/0.
    #[test]
    fn scene_4_outdated_service_drifts_in_two_files() {
        let c = rendered();
        assert!(!arch_scaffold::drift(&c.root, NAME).unwrap().drifted());
        make_outdated(&c.root);
        let d = arch_scaffold::drift(&c.root, NAME).unwrap();
        let differ: Vec<(&str, Option<u32>)> = d
            .files
            .iter()
            .filter_map(|(p, f)| match f {
                arch_scaffold::FileDrift::Differs { version, .. } => Some((p.as_str(), *version)),
                _ => None,
            })
            .collect();
        assert_eq!(
            differ,
            [
                ("arch/services/foo/src/lib.rs", Some(1)),
                ("arch/services/foo/tests/contract.rs", Some(0)),
            ]
        );
        assert!(d.extra.is_empty());
    }
}
