//! `crossdb-testreport run [--title <t>] [--summary <file>] [--log <file>] -- <command> [args...]`
//!
//! Runs the command with its stdout and stderr joined into one pipe (so lines keep their order), streams the output,
//! appends a Markdown report to `--summary` (in CI, `$GITHUB_STEP_SUMMARY`), writes the full output to `--log`,
//! and exits with the command's exit code.
#![forbid(unsafe_code)]

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::process::{Command, ExitCode};
use std::time::Instant;

const USAGE: &str = "usage: crossdb-testreport run [--title <t>] [--summary <file>] [--log <file>] -- <command> [args...]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("crossdb-testreport: {message}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<u8, String> {
    let Some(("run", rest)) = args.split_first().map(|(c, r)| (c.as_str(), r)) else {
        return Err("expected the 'run' command".into());
    };
    let split = rest
        .iter()
        .position(|a| a == "--")
        .ok_or("expected '--' before the command")?;
    let (options, command) = (&rest[..split], &rest[split + 1..]);
    let (program, program_args) = command
        .split_first()
        .ok_or("expected a command after '--'")?;
    let mut title = "CrossDB tests".to_string();
    let mut summary = None;
    let mut log = None;
    for pair in options.chunks(2) {
        match pair {
            [flag, value] if flag == "--title" => title = value.clone(),
            [flag, value] if flag == "--summary" => summary = Some(value.clone()),
            [flag, value] if flag == "--log" => log = Some(value.clone()),
            other => return Err(format!("unexpected option {other:?}")),
        }
    }

    let (mut reader, writer) = io::pipe().map_err(|e| format!("cannot create a pipe: {e}"))?;
    let mut cmd = Command::new(program);
    cmd.args(program_args)
        .stdout(
            writer
                .try_clone()
                .map_err(|e| format!("cannot clone the pipe: {e}"))?,
        )
        .stderr(writer);
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start '{program}': {e}"))?;
    // The Command holds the pipe's write ends; drop it so the read below ends when the child exits.
    drop(cmd);

    let mut captured = Vec::new();
    let mut buf = [0u8; 8192];
    let mut stdout = io::stdout();
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("cannot read the output: {e}"))?;
        if n == 0 {
            break;
        }
        captured.extend_from_slice(&buf[..n]);
        let _ = stdout.write_all(&buf[..n]);
        let _ = stdout.flush();
    }
    let status = child
        .wait()
        .map_err(|e| format!("cannot wait for '{program}': {e}"))?;
    let wall = started.elapsed();
    let code = status.code().unwrap_or(1);

    let text = String::from_utf8_lossy(&captured);
    let suites = crossdb_testreport::parse(&text);
    let command_line = command.join(" ");
    let md = crossdb_testreport::markdown(&title, &command_line, code, wall, &suites);
    if let Some(path) = summary {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("cannot open the summary file {path}: {e}"))?;
        file.write_all(md.as_bytes())
            .map_err(|e| format!("cannot write the summary: {e}"))?;
    } else {
        println!("\n{md}");
    }
    if let Some(path) = log {
        fs::write(&path, captured).map_err(|e| format!("cannot write the log {path}: {e}"))?;
    }
    Ok(u8::try_from(code).unwrap_or(1))
}
