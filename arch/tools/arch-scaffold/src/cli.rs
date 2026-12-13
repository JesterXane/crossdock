//! The command line: `arch-scaffold new` and `arch-scaffold drift`.

use std::io::Write;
use std::path::PathBuf;

use crate::{NewOptions, Params};

pub const USAGE: &str = "\
usage:
  arch-scaffold new <name> [--context <text>] [--owner <word>] [--tier 1|2|3] [--port <n>] [--root <repo>]
      Creates the Rust service <name> in arch/services/<name>, with its contract contracts/<name>.cxi, from the
      golden-path template. Then `cargo build` and `cargo test` in arch/ pass with no edits. Needs rustfmt, cargo and
      dotnet. Defaults: context = <Name>, owner crossdock-core, tier 3, port 8080.
  arch-scaffold drift <name> [--root <repo>]
      Compares the service in arch/services/<name> with the current template, rendered with the parameters in its
      service.cxd, and prints a diff per file.
<name>   a lowercase letter, then lowercase letters and digits, at most 32 characters
--root   the repository root (default: the current folder)
Exit code: 0 on success (drift: no differences), 1 when drift finds differences, 2 on a usage error or a failure.";

/// Runs the command line with `args` (without the program name). Returns the exit code.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    match parse(args) {
        Err(e) => {
            let _ = writeln!(err, "arch-scaffold: {e}\n{USAGE}");
            2
        }
        Ok((cmd, root, params)) if cmd == "new" => {
            let log_out: Box<dyn FnMut(&str)> = Box::new(|l| println!("  {l}"));
            let _ = writeln!(out, "arch-scaffold new {}:", params.name);
            let _ = out.flush();
            match crate::new(
                &root,
                &params,
                NewOptions {
                    dotnet: true,
                    log: log_out,
                },
            ) {
                Ok(c) => {
                    let _ = writeln!(out, "created:");
                    for f in &c.created {
                        let _ = writeln!(out, "  {f}");
                    }
                    let _ = writeln!(out, "edited:");
                    for f in &c.edited {
                        let _ = writeln!(out, "  {f}");
                    }
                    let _ = writeln!(
                        out,
                        "next: in arch/, `cargo build` and `cargo test -p {}`; serve it with `cargo run -p {}`.",
                        params.name, params.name
                    );
                    0
                }
                Err(e) => {
                    let _ = writeln!(err, "arch-scaffold: {e}");
                    2
                }
            }
        }
        Ok((_, root, params)) => match crate::drift(&root, &params.name) {
            Ok(d) => {
                let _ = write!(out, "{}", d.report());
                i32::from(d.drifted())
            }
            Err(e) => {
                let _ = writeln!(err, "arch-scaffold: {e}");
                2
            }
        },
    }
}

fn parse(args: &[String]) -> Result<(String, PathBuf, Params), String> {
    let Some((cmd, rest)) = args.split_first() else {
        return Err("a command is required".into());
    };
    if cmd != "new" && cmd != "drift" {
        return Err(format!("unknown command '{cmd}'"));
    }
    let Some((name, rest)) = rest.split_first() else {
        return Err(format!("{cmd} needs a service name"));
    };
    crate::check_name(name)?;
    let mut p = Params::defaults(name);
    let mut root = PathBuf::from(".");
    let mut i = 0;
    while i < rest.len() {
        let value = rest.get(i + 1);
        let flag = rest[i].as_str();
        let new_only = matches!(flag, "--context" | "--owner" | "--tier" | "--port");
        if new_only && cmd != "new" {
            return Err(format!("{flag} is an option of new only"));
        }
        let v = match (flag, value) {
            ("--root" | "--context" | "--owner" | "--tier" | "--port", Some(v)) => v.clone(),
            (f, _) => return Err(format!("unexpected argument '{f}'")),
        };
        match flag {
            "--root" => root = PathBuf::from(v),
            "--context" => p.context = v,
            "--owner" => p.owner = v,
            "--tier" => {
                p.tier = v
                    .parse()
                    .map_err(|_| format!("tier '{v}' is not 1, 2 or 3"))?
            }
            _ => {
                p.port = v
                    .parse()
                    .map_err(|_| format!("port '{v}' is not 1 to 65535"))?
            }
        }
        i += 2;
    }
    p.check()?;
    Ok((cmd.clone(), root, p))
}
