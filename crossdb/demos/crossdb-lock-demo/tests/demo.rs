//! The DB 17a demo runs end to end and shows each step.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::process::Command;

#[test]
fn the_demo_refuses_b_names_a_and_reopens_after_the_kill() {
    let work = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("lock-demo-{}", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_crossdb-lock-demo"))
        .arg("--work")
        .arg(&work)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let a_pid = stdout
        .lines()
        .find_map(|l| l.split("A holds it: PID ").nth(1))
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| panic!("{stdout}"))
        .to_string();
    assert!(
        stdout.contains(&format!("refused\x1b[0m: in use by PID {a_pid} on ")),
        "{stdout}"
    );
    assert!(stdout.contains("event=storage.in_use dir="), "{stdout}");
    assert!(stdout.contains(&format!(" pid={a_pid} ")), "{stdout}");
    assert!(
        stdout.contains(&format!("crossdb.lock still names PID {a_pid}")),
        "{stdout}"
    );
    let b_pid = stdout
        .lines()
        .find_map(|l| l.split("crossdb.lock now names B: PID ").nth(1))
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| panic!("{stdout}"));
    assert_ne!(b_pid, a_pid);
    assert!(!work.exists());
}

#[test]
fn hold_and_open_work_by_hand() {
    use std::io::{BufRead, BufReader, Write};
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("lock-demo-hand-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let exe = env!("CARGO_BIN_EXE_crossdb-lock-demo");
    let mut holder = Command::new(exe)
        .args(["hold".as_ref(), dir.as_os_str(), "server".as_ref()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(holder.stdout.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    assert!(
        first.starts_with(&format!("HOLDING PID {} on ", holder.id())),
        "{first}"
    );
    assert!(first.contains("(server, crossdb "), "{first}");

    let refused = Command::new(exe).arg("open").arg(&dir).output().unwrap();
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused.stdout)
            .contains(&format!("in use by PID {}", holder.id()))
    );

    writeln!(holder.stdin.take().unwrap()).unwrap();
    assert_eq!(lines.next().unwrap().unwrap(), "released");
    assert!(holder.wait().unwrap().success());
    let opened = Command::new(exe).arg("open").arg(&dir).output().unwrap();
    assert!(
        opened.status.success(),
        "{}",
        String::from_utf8_lossy(&opened.stderr)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
