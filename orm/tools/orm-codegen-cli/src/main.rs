//! `orm-codegen-cli`: the ORM's command-line code generator (ORM 6, JAM-963; wiki ORM-CSharp-Output).
//!
//! ```text
//! orm-codegen-cli csharp <schema.cxs> --out <dir> --namespace <ns>
//! ```
//!
//! Writes `<dir>/<file stem>.g.cs`. A refused file writes nothing and prints its error in MSBuild's canonical format
//! (decision 8), so `dotnet build` fails with the error located in the schema file. Exit codes: 0 generated, 1
//! refused, 2 a usage or I/O error.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: orm-codegen-cli csharp <schema.cxs> --out <dir> --namespace <ns>";

struct Args {
    schema: PathBuf,
    out: PathBuf,
    namespace: String,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let [cmd, rest @ ..] = args else {
        return Err(USAGE.to_string());
    };
    if cmd != "csharp" {
        return Err(format!("unknown command `{cmd}`\n{USAGE}"));
    }
    let (mut schema, mut out, mut namespace) = (None, None, None);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--out" => out = it.next().map(PathBuf::from),
            "--namespace" => namespace = it.next().cloned(),
            s if s.starts_with("--") => return Err(format!("unknown option `{s}`\n{USAGE}")),
            s if schema.is_none() => schema = Some(PathBuf::from(s)),
            s => return Err(format!("unexpected argument `{s}`\n{USAGE}")),
        }
    }
    match (schema, out, namespace) {
        (Some(schema), Some(out), Some(namespace)) => Ok(Args {
            schema,
            out,
            namespace,
        }),
        _ => Err(USAGE.to_string()),
    }
}

/// The error MSBuild shows for a failure outside the schema's text (decision 8): located at the file itself.
fn tool_error(file: &Path, message: &str) -> String {
    format!("{}: error ORM-toolchain: {message}", file.display())
}

fn run(args: &Args) -> Result<(), (u8, String)> {
    let src = std::fs::read(&args.schema).map_err(|e| {
        (
            2,
            tool_error(&args.schema, &format!("cannot read the schema file: {e}")),
        )
    })?;
    let shown = args.schema.display().to_string();
    let code = match orm_codegen::generate_csharp_file(src, &args.namespace) {
        Ok(Ok(code)) => code,
        Ok(Err(refusal)) => return Err((1, refusal.msbuild(&shown))),
        Err(e) => return Err((2, tool_error(&args.schema, &e))),
    };
    let stem = args
        .schema
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| (2, tool_error(&args.schema, "the schema file has no name")))?;
    std::fs::create_dir_all(&args.out).map_err(|e| {
        (
            2,
            tool_error(&args.out, &format!("cannot create the directory: {e}")),
        )
    })?;
    let target = args.out.join(format!("{stem}.g.cs"));
    // Written beside the target, then renamed over it, so a build never compiles half a file.
    let partial = args.out.join(format!("{stem}.g.cs.partial"));
    std::fs::write(&partial, code)
        .and_then(|()| std::fs::rename(&partial, &target))
        .map_err(|e| (2, tool_error(&target, &format!("cannot write: {e}"))))?;
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, message)) => {
            eprintln!("{message}");
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_the_csharp_command() {
        let a = parse(&s(&[
            "csharp",
            "pim.cxs",
            "--out",
            "obj/orm",
            "--namespace",
            "Crossdock.Pim.Orm",
        ]))
        .unwrap();
        assert_eq!(a.schema, PathBuf::from("pim.cxs"));
        assert_eq!(a.out, PathBuf::from("obj/orm"));
        assert_eq!(a.namespace, "Crossdock.Pim.Orm");
    }

    #[test]
    fn refuses_bad_usage() {
        assert!(parse(&s(&[])).is_err());
        assert!(parse(&s(&["rust", "x.cxs"])).is_err());
        assert!(parse(&s(&["csharp", "x.cxs", "--out", "o"])).is_err());
        assert!(
            parse(&s(&[
                "csharp",
                "x.cxs",
                "y.cxs",
                "--out",
                "o",
                "--namespace",
                "N"
            ]))
            .is_err()
        );
        assert!(
            parse(&s(&[
                "csharp",
                "x.cxs",
                "--bad",
                "--out",
                "o",
                "--namespace",
                "N"
            ]))
            .is_err()
        );
    }
}
