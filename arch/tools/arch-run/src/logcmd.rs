//! `arch-run log` (JAM-727 decision 129): prints an instance's run logs from the node's state directory, the
//! operator's way to read them until they are shipped to OBS (decision 16). It reads the files directly, so it needs
//! no running runner; the run logs are root's (`<state>/logs` has mode 0700, decision 133).
//!
//! ```text
//! arch-run log --state D --id <32 hex> [--start N]
//! ```
//!
//! Without `--start` it prints every start's log in order. Each file prints its tags, then one row per record:
//! `stdout` or `stderr` and the line, `exit` and how the entry ended, or `dropped` and how many lines the cap
//! dropped. A line split at 64 KiB or cut at the end of its stream ends with ` (continues)` (wiki
//! ARCH-Run-Log-Format, the `open` flag). Bytes after the last good record are reported, never printed. A line's
//! bytes are the entry's own, so control characters other than tab are printed escaped (`\x1b`), and bytes that
//! are not UTF-8 are printed as U+FFFD, so a log can't move the terminal's cursor or change its settings.

use crate::api::Exit;
use crate::flags::{Flags, Times};
use crate::runlog::{self, Body, Log, Stream};
use crate::state::{id_hex, parse_id};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

pub const USAGE: &str = "  arch-run log     --state D --id <32 hex> [--start N]";

const FLAGS: &[(&str, Times)] = &[
    ("state", Times::Once),
    ("id", Times::Once),
    ("start", Times::Once),
];

/// `text` with every control character but tab escaped as `\xNN`, and a backslash as `\\`.
pub fn escape(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push('\t'),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            // C1 controls (U+0080 to U+009F) are control characters too.
            c if (0x80..=0x9f).contains(&(c as u32)) => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn exit_text(e: Exit) -> String {
    match e {
        Exit::None => "not known".into(),
        Exit::Code(c) => format!("code {c}"),
        Exit::Signal(s) => format!("signal {s}"),
    }
}

/// One file's text.
pub fn render(log: &Log) -> String {
    let h = &log.header;
    let mut out = format!(
        "unit {}  instance {}  start {}  release {}  node {}\n",
        h.unit,
        id_hex(&h.instance),
        h.start,
        h.release,
        h.node
    );
    for r in &log.records {
        match &r.body {
            Body::Line {
                stream,
                open,
                bytes,
            } => {
                let s = match stream {
                    Stream::Stdout => "stdout",
                    Stream::Stderr => "stderr",
                };
                let more = if *open { " (continues)" } else { "" };
                let _ = writeln!(out, "{s}  {}{more}", escape(bytes));
            }
            Body::Exit(e) => {
                let _ = writeln!(out, "exit    {}", exit_text(*e));
            }
            Body::Dropped(n) => {
                let _ = writeln!(out, "dropped {n} lines (over --log-max-bytes)");
            }
        }
    }
    if log.torn_tail > 0 {
        let _ = writeln!(
            out,
            "torn tail: {} bytes after the last good record, not printed",
            log.torn_tail
        );
    }
    out
}

/// The start numbers that have a log file in `dir`, ascending.
pub fn starts(dir: &Path) -> std::io::Result<Vec<u32>> {
    let mut n: Vec<u32> = fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.strip_suffix(".cxl")?.parse().ok()
        })
        .collect();
    n.sort_unstable();
    Ok(n)
}

/// Runs `arch-run log`; `Err` is the text to print on standard error.
pub fn run(args: &[String]) -> Result<(), String> {
    let f = Flags::parse(args, FLAGS)?;
    let state = Path::new(f.required("state")?);
    let v = f.required("id")?;
    let id = parse_id(v).filter(|i| *i != [0; 16]).ok_or_else(|| {
        format!("--id {v:?} is not 32 lower-case hex digits naming a non-zero ID")
    })?;
    let dir = state.join("logs").join(id_hex(&id));
    let list = match f.get("start") {
        Some(s) => vec![
            s.parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("--start {s:?} is not a start number"))?,
        ],
        None => starts(&dir).map_err(|e| format!("{}: {e}", dir.display()))?,
    };
    if list.is_empty() {
        return Err(format!("{}: no run logs", dir.display()));
    }
    let mut out = String::new();
    for (i, n) in list.iter().enumerate() {
        let path = dir.join(format!("{n}.cxl"));
        let log = runlog::read_file(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&render(&log));
    }
    print!("{out}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runlog::{Header, Record};

    #[test]
    fn control_characters_are_escaped() {
        assert_eq!(escape(b"plain\ttab"), "plain\ttab");
        assert_eq!(escape(b"\x1b[2Jcleared"), "\\x1b[2Jcleared");
        assert_eq!(escape(b"back\\slash\r"), "back\\\\slash\\x0d");
        assert_eq!(escape("c1\u{9b}".as_bytes()), "c1\\u{9b}");
        assert_eq!(escape(b"bad \xff byte"), "bad \u{fffd} byte");
    }

    #[test]
    fn a_log_prints_its_tags_lines_exit_and_torn_tail() {
        let line = |stream, open, t: &str| Body::Line {
            stream,
            open,
            bytes: t.as_bytes().to_vec(),
        };
        let log = Log {
            header: Header {
                instance: [0xab; 16],
                start: 2,
                unit: "probe-unit".into(),
                release: "r1".into(),
                node: "node-1".into(),
            },
            records: [
                line(Stream::Stdout, false, "line 1000"),
                line(Stream::Stderr, true, "half"),
                Body::Dropped(3),
                Body::Exit(Exit::Signal(6)),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, body)| Record {
                seq: i as u64 + 1,
                body,
            })
            .collect(),
            torn_tail: 37,
        };
        assert_eq!(
            render(&log),
            format!(
                "unit probe-unit  instance {}  start 2  release r1  node node-1\n\
                 stdout  line 1000\n\
                 stderr  half (continues)\n\
                 dropped 3 lines (over --log-max-bytes)\n\
                 exit    signal 6\n\
                 torn tail: 37 bytes after the last good record, not printed\n",
                "ab".repeat(16)
            )
        );
    }

    #[test]
    fn starts_are_listed_in_number_order() {
        let dir = std::env::temp_dir().join(format!("arch-run-logcmd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in ["10.cxl", "2.cxl", "1.cxl", "notes.txt", "x.cxl"] {
            fs::write(dir.join(name), b"").unwrap();
        }
        let got = starts(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(got, [1, 2, 10]);
    }
}
