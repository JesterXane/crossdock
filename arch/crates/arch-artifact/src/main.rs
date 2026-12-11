//! `arch-artifact`: builds, signs, shows and verifies artifacts on a build machine (ARCH 59, decision 32). Nodes run
//! `arch-run`, which reads artifacts; they never carry this tool or a signing key.
#![forbid(unsafe_code)]

use arch_artifact::{build, describe, keyfile, manifest, signed, store::Store};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage:
  arch-artifact keygen --out <key file>
      Creates a new signing key file (mode 600; never overwrites) and prints its public key.
  arch-artifact build --descriptor <service.cxd> --dir <folder> --release <release> --key <key file> --source <dir>
      Copies every file under <folder> into the directory source <dir>, builds the manifest from the descriptor's
      run: section (format 3), signs it and writes <dir>/artifacts/<unit>/<release>.cxa.
  arch-artifact show --trusted <file> <artifact.cxa>
      Checks the signature against the trusted keys, then prints the manifest, one fact per line.
  arch-artifact verify --trusted <file> --source <dir> <artifact.cxa>
      As show, then checks every file of the manifest is in the source with the right size and SHA-512.
Exit code: 0 on success, 1 if an artifact or file is refused, 2 on a usage or I/O error.";

enum Failure {
    Usage(String),
    Io(String),
    Refused(String),
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Failure::Io(e.to_string())
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(m)) => {
            eprintln!("arch-artifact: {m}\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Io(m)) => {
            eprintln!("arch-artifact: {m}");
            ExitCode::from(2)
        }
        Err(Failure::Refused(m)) => {
            eprintln!("arch-artifact: refused: {m}");
            ExitCode::from(1)
        }
    }
}

/// `--name value` options and positional arguments. Every option takes a value and may appear once.
fn options(
    args: &[String],
    allowed: &[&str],
) -> Result<(BTreeMap<String, String>, Vec<String>), Failure> {
    let mut opts = BTreeMap::new();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(name) = a.strip_prefix("--") {
            if !allowed.contains(&name) {
                return Err(Failure::Usage(format!("unknown option --{name}")));
            }
            let v = it
                .next()
                .ok_or_else(|| Failure::Usage(format!("--{name} needs a value")))?;
            if opts.insert(name.to_string(), v.clone()).is_some() {
                return Err(Failure::Usage(format!("--{name} given twice")));
            }
        } else {
            rest.push(a.clone());
        }
    }
    Ok((opts, rest))
}

fn need<'a>(opts: &'a BTreeMap<String, String>, name: &str) -> Result<&'a str, Failure> {
    opts.get(name)
        .map(String::as_str)
        .ok_or_else(|| Failure::Usage(format!("--{name} is required")))
}

fn one_artifact(rest: &[String]) -> Result<PathBuf, Failure> {
    match rest {
        [p] => Ok(PathBuf::from(p)),
        _ => Err(Failure::Usage("give exactly one artifact file".into())),
    }
}

fn run(args: &[String]) -> Result<(), Failure> {
    let Some((cmd, args)) = args.split_first() else {
        return Err(Failure::Usage("no command".into()));
    };
    match cmd.as_str() {
        "keygen" => {
            let (o, rest) = options(args, &["out"])?;
            if !rest.is_empty() {
                return Err(Failure::Usage("keygen takes no arguments".into()));
            }
            let key = keyfile::create(Path::new(need(&o, "out")?))?;
            println!("{}", signed::hex(&key.public_key()));
            Ok(())
        }
        "build" => {
            let (o, rest) = options(args, &["descriptor", "dir", "release", "key", "source"])?;
            if !rest.is_empty() {
                return Err(Failure::Usage("build takes no arguments".into()));
            }
            let desc_path = need(&o, "descriptor")?;
            let d = arch_descriptor::parse(&fs::read(desc_path)?).map_err(|e| {
                Failure::Refused(format!("{desc_path}:{}: {}: {}", e.pos, e.code, e.message))
            })?;
            let release = need(&o, "release")?;
            let spec = describe::spec(&d, release).ok_or_else(|| {
                Failure::Refused(format!(
                    "{desc_path} has no run: section (service descriptor format 3)"
                ))
            })?;
            let key = keyfile::read(Path::new(need(&o, "key")?))?;
            let source = Store::open(Path::new(need(&o, "source")?))?;
            let m = build::from_dir(Path::new(need(&o, "dir")?), &source, spec).map_err(
                |e| match e {
                    build::BuildError::Io(e) => Failure::Io(e.to_string()),
                    other => Failure::Refused(other.to_string()),
                },
            )?;
            let bytes = signed::seal(&m, &key).map_err(|e| Failure::Refused(e.to_string()))?;
            let out = source.artifact_path(&m.unit, &m.release);
            write_artifact(&out, &bytes)?;
            println!("{}", out.display());
            println!(
                "{} files, signed by {}",
                m.files.len(),
                signed::hex(&key.public_key())
            );
            Ok(())
        }
        "show" => {
            let (o, rest) = options(args, &["trusted"])?;
            let opened = open(&one_artifact(&rest)?, need(&o, "trusted")?)?;
            println!("signer {}", signed::hex(&opened.signer));
            println!("digest {}", signed::hex(&opened.digest));
            print!("{}", manifest::canonical(&opened.manifest));
            Ok(())
        }
        "verify" => {
            let (o, rest) = options(args, &["trusted", "source"])?;
            let opened = open(&one_artifact(&rest)?, need(&o, "trusted")?)?;
            let source = Store::open(Path::new(need(&o, "source")?))?;
            // Copy every file through a scratch store: ingest re-hashes it and refuses any mismatch.
            let scratch =
                std::env::temp_dir().join(format!("arch-artifact-verify-{}", std::process::id()));
            let check = Store::open(&scratch)?;
            let result = check.fill_from(&source, &opened.manifest);
            let _ = fs::remove_dir_all(&scratch);
            let r = result.map_err(|e| Failure::Refused(e.to_string()))?;
            println!(
                "ok: signature, manifest and {} files ({} bytes) check",
                opened.manifest.files.len(),
                r.bytes
            );
            Ok(())
        }
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => Err(Failure::Usage(format!("unknown command {other}"))),
    }
}

fn open(path: &Path, trusted: &str) -> Result<signed::Opened, Failure> {
    let keys = keyfile::read_trusted(Path::new(trusted))?;
    let bytes = fs::read(path)?;
    signed::open(&bytes, &keys).map_err(|e| Failure::Refused(format!("{}: {e}", path.display())))
}

/// Writes an artifact under a temporary name, syncs it and renames it into place. An artifact is never replaced by
/// different bytes: a release is immutable.
fn write_artifact(out: &Path, bytes: &[u8]) -> Result<(), Failure> {
    if let Ok(existing) = fs::read(out) {
        return if existing == bytes {
            Ok(())
        } else {
            Err(Failure::Refused(format!(
                "{} exists with different bytes; a release is never rebuilt",
                out.display()
            )))
        };
    }
    let dir = out.parent().expect("an artifact path has a directory");
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".tmp-{}", std::process::id()));
    {
        use std::io::Write;
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, out)?;
    crossdb_sys::sync_dir(dir)?;
    Ok(())
}
