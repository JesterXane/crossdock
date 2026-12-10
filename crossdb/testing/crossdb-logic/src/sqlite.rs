//! SQLite as a reference engine: one long-running `sqlite3` shell process per engine (decision Q), built from the
//! pinned amalgamation by [`crate::oracles::build_sqlite`].
//!
//! The shell runs with `-batch` and `.mode quote`, which prints each row on one line as SQL literals, so types survive:
//! `1` is an integer, `1.0` a real, `'a'` text and `NULL` NULL. Text holding a control character is printed as
//! `unistr('...')`. After each statement the driver sends two markers: `SELECT 'crossdb-logic-end';`, whose output
//! line ends the statement's rows on stdout, and `SELECT crossdb_logic_mark;`, a deliberate "no such column" error
//! whose message ends the statement's errors on stderr. So an error is tied to its statement and the session, with its
//! tables, survives it (sqllogictest's `statement error` relies on that). If the process stops, the next statement
//! starts a fresh one.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use crate::ast::{Dialect, Statement};
use crate::engine::{Engine, EngineError};
use crate::value::{Row, Value};

const END: &str = "'crossdb-logic-end'";
const MARK: &str = "crossdb_logic_mark";
/// How long to wait for the stderr marker once stdout's marker has arrived: the shell writes it right after.
const MARK_WAIT: Duration = Duration::from_secs(30);

/// Why a statement failed.
enum SendError {
    /// SQLite refused the statement; the session goes on.
    Refused(String),
    /// The process stopped or the pipes broke.
    Stopped(String),
}

struct Process {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    /// stderr lines, read on their own thread so a full stderr pipe can never stall the shell.
    stderr: Receiver<String>,
}

impl Process {
    fn spawn(exe: &Path) -> Result<Process, EngineError> {
        let mut child = Command::new(exe)
            .args(["-batch", ":memory:"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| EngineError::new(format!("could not start {}: {e}", exe.display())))?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = BufReader::new(child.stdout.take().expect("piped"));
        let err_pipe = BufReader::new(child.stderr.take().expect("piped"));
        let (tx, stderr) = channel();
        std::thread::spawn(move || {
            for line in err_pipe.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut p = Process {
            child,
            stdin,
            stdout,
            stderr,
        };
        p.send(".mode quote").map_err(|e| match e {
            SendError::Refused(m) | SendError::Stopped(m) => EngineError::new(m),
        })?;
        Ok(p)
    }

    /// Sends one input (a statement or a dot command) and the two markers, and returns the lines printed before them.
    fn send(&mut self, input: &str) -> Result<Vec<String>, SendError> {
        let terminated = if input.starts_with('.') {
            format!("{input}\n")
        } else {
            format!("{input};\n")
        };
        let wrote = self
            .stdin
            .write_all(terminated.as_bytes())
            .and_then(|_| {
                self.stdin
                    .write_all(format!("SELECT {END};\nSELECT {MARK};\n").as_bytes())
            })
            .and_then(|_| self.stdin.flush());
        if let Err(e) = wrote {
            return Err(self.stopped(&format!("writing to sqlite3: {e}")));
        }
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            match self.stdout.read_line(&mut line) {
                Ok(0) => return Err(self.stopped("sqlite3 closed its output")),
                Err(e) => return Err(self.stopped(&format!("reading from sqlite3: {e}"))),
                Ok(_) => {
                    let line = line.trim_end_matches(['\n', '\r']);
                    if line == END {
                        break;
                    }
                    lines.push(line.to_string());
                }
            }
        }
        // The marker's error is "... no such column: crossdb_logic_mark", then the statement and a caret line, which
        // may arrive after the marker line; those, and every caret line, are not part of the statement's error.
        let mut errors = Vec::new();
        loop {
            match self.stderr.recv_timeout(MARK_WAIT) {
                Ok(l) if l.contains(&format!("no such column: {MARK}")) => break,
                Ok(l) if l.contains(MARK) || l.trim_start().starts_with('^') => {}
                Ok(l) => errors.push(l),
                Err(_) => return Err(self.stopped("sqlite3 did not report its marker error")),
            }
        }
        if errors.is_empty() {
            Ok(lines)
        } else {
            Err(SendError::Refused(errors.join("\n")))
        }
    }

    fn stopped(&mut self, why: &str) -> SendError {
        let _ = self.child.kill();
        let status = self.child.wait().ok();
        let rest: Vec<String> = self.stderr.try_iter().collect();
        SendError::Stopped(format!(
            "sqlite3 stopped ({}; {why}): {}",
            status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "unknown status".into()),
            rest.join("\n")
        ))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.stdin.write_all(b".quit\n");
        let _ = self.stdin.flush();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// SQLite through its shell.
pub struct Sqlite {
    exe: PathBuf,
    process: Option<Process>,
}

impl Sqlite {
    /// Starts the shell at `exe`.
    pub fn start(exe: &Path) -> Result<Sqlite, EngineError> {
        Ok(Sqlite {
            exe: exe.to_path_buf(),
            process: Some(Process::spawn(exe)?),
        })
    }

    /// Starts the shell at [`crate::oracles::sqlite_path`], or `None` when it is not built.
    pub fn from_env() -> Option<Result<Sqlite, EngineError>> {
        let exe = crate::oracles::sqlite_path();
        exe.exists().then(|| Sqlite::start(&exe))
    }

    /// Runs SQL text (one statement, no trailing `;`) and returns its rows.
    pub fn sql(&mut self, sql: &str) -> Result<Vec<Row>, EngineError> {
        if self.process.is_none() {
            self.process = Some(Process::spawn(&self.exe)?);
        }
        let p = self.process.as_mut().expect("started above");
        match p.send(sql) {
            Ok(lines) => lines.iter().map(|l| parse_row(l)).collect(),
            Err(SendError::Refused(m)) => Err(EngineError::new(m)),
            Err(SendError::Stopped(m)) => {
                self.process = None;
                Err(EngineError::new(m))
            }
        }
    }
}

impl Engine for Sqlite {
    fn name(&self) -> &str {
        "sqlite"
    }

    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn execute(&mut self, stmt: &Statement) -> Result<Vec<Row>, EngineError> {
        let text = self.text(stmt);
        self.sql(&text)
    }

    fn reset(&mut self) -> Result<(), EngineError> {
        if self.process.is_none() {
            self.process = Some(Process::spawn(&self.exe)?);
            return Ok(());
        }
        self.sql(".open :memory:").map(|_| ())
    }
}

/// Parses one `.mode quote` row.
pub fn parse_row(line: &str) -> Result<Row, EngineError> {
    let bad = |why: &str| EngineError::new(format!("unreadable sqlite3 row ({why}): {line}"));
    let b = line.as_bytes();
    let mut i = 0;
    let mut row = Vec::new();
    loop {
        let (v, next) = if b[i..].starts_with(b"'") {
            let (s, n) = quoted(line, i).ok_or_else(|| bad("unterminated text"))?;
            (Value::Text(s), n)
        } else if b[i..].starts_with(b"unistr('") {
            let (s, n) = quoted(line, i + 7).ok_or_else(|| bad("unterminated unistr"))?;
            if b.get(n) != Some(&b')') {
                return Err(bad("unistr without its `)`"));
            }
            (
                Value::Text(unistr(&s).ok_or_else(|| bad("bad unistr escape"))?),
                n + 1,
            )
        } else {
            let end = line[i..].find(',').map(|e| i + e).unwrap_or(line.len());
            let tok = &line[i..end];
            let v = if tok == "NULL" {
                Value::Null
            } else if tok.starts_with("X'") || tok.starts_with("x'") {
                return Err(bad("BLOB values are outside the subset"));
            } else if let Ok(n) = tok.parse::<i64>() {
                Value::Int(n)
            } else if let Ok(r) = tok.parse::<f64>() {
                Value::Real(r)
            } else {
                return Err(bad("unknown token"));
            };
            (v, end)
        };
        row.push(v);
        match b.get(next) {
            None => return Ok(row),
            Some(b',') => i = next + 1,
            Some(_) => return Err(bad("expected `,`")),
        }
    }
}

/// A `'...'` literal starting at `start`, with `''` for a quote; returns the text and the index after it.
fn quoted(line: &str, start: usize) -> Option<(String, usize)> {
    let b = line.as_bytes();
    let mut i = start + 1;
    let mut out = String::new();
    let mut from = i;
    while i < b.len() {
        if b[i] == b'\'' {
            out.push_str(&line[from..i]);
            if b.get(i + 1) == Some(&b'\'') {
                out.push('\'');
                i += 2;
                from = i;
                continue;
            }
            return Some((out, i + 1));
        }
        i += 1;
    }
    None
}

/// Decodes the escapes of SQLite's `unistr()`: `\\`, `\XXXX`, `\uXXXX`, `\+XXXXXX` and `\UXXXXXXXX`.
fn unistr(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let digits = match chars.peek()? {
            '\\' => {
                chars.next();
                out.push('\\');
                continue;
            }
            'u' => {
                chars.next();
                4
            }
            '+' => {
                chars.next();
                6
            }
            'U' => {
                chars.next();
                8
            }
            _ => 4,
        };
        let hex: String = (0..digits).filter_map(|_| chars.next()).collect();
        if hex.len() != digits {
            return None;
        }
        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_mode_rows_parse_with_their_types() {
        assert_eq!(
            parse_row("1.0,'x,y''',NULL").unwrap(),
            vec![Value::Real(1.0), Value::Text("x,y'".into()), Value::Null]
        );
        assert_eq!(
            parse_row("1.0e+300,'',-3,9223372036854775807").unwrap(),
            vec![
                Value::Real(1e300),
                Value::Text(String::new()),
                Value::Int(-3),
                Value::Int(i64::MAX)
            ]
        );
        assert_eq!(
            parse_row("unistr('l\\u000a2'),0").unwrap(),
            vec![Value::Text("l\n2".into()), Value::Int(0)]
        );
        assert!(parse_row("X'00'").is_err());
        assert!(parse_row("'open").is_err());
    }
}
