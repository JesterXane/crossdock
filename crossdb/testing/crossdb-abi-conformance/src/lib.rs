//! The C ABI conformance suite's Rust side (wiki CrossDB-C-ABI, "Conformance protocol"; DB 27 decisions 42 to 44).
//!
//! - [`plan`] turns the `abi` cases of `crossql-corpus/2` into a step script for one run (one mode, one database).
//! - [`Transcript::read`] reads what a driver printed.
//! - [`compare`] checks every case's transcript against its expected outcome.
//!
//! The drivers (C in `driver/conformance.c`, C# in `src/Crossdock.CrossDb.Native`) only run steps and print what
//! the ABI returned; the corpus reader and the comparison live here, once.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crossdb_crossql_corpus::check::{self, Loaded};
use crossdb_crossql_corpus::corpus::{Case, Item};
pub use crossdb_crossql_corpus::outcome::{
    TBatch, TCase, TColumn, TError, TValue, by_text, compare_case, hex, unhex,
};
use crossdb_crossql_corpus::value::Value as CValue;
use crossdb_types::record::encode_value;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

/// `CROSSDB_LANG_CROSSQL` and `CROSSDB_LANG_COMMAND`.
const LANG_CROSSQL: u32 = 1;
const LANG_COMMAND: u32 = 2;

/// The two ways every case runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `crossdb_execute` and `crossdb_fetch`.
    Execute,
    /// `crossdb_submit`, `crossdb_wait`, `crossdb_poll` and the reply.
    Queue,
}

impl Mode {
    pub const ALL: [Mode; 2] = [Mode::Execute, Mode::Queue];

    pub fn name(self) -> &'static str {
        match self {
            Mode::Execute => "execute",
            Mode::Queue => "queue",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.name() == s)
    }
}

/// The workspace root (`crossdb/`).
pub fn workspace_root() -> PathBuf {
    canonical(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

/// `path` canonicalized, without the verbatim prefix Windows adds (`\\?\C:\...` becomes `C:\...`, and
/// `\\?\UNC\server\share` becomes `\\server\share`), because `cl.exe` and `cmd` can't open verbatim paths.
/// Falls back to `path` itself when it can't be canonicalized.
pub fn canonical(path: &Path) -> PathBuf {
    match path.canonicalize() {
        Ok(c) => strip_verbatim(&c),
        Err(_) => path.to_path_buf(),
    }
}

/// `path` without a Windows verbatim prefix (`\\?\` or `\\?\UNC\`); any other path unchanged.
pub fn strip_verbatim(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// The `abi` cases: every file of version 2's golden directory, read. Problems are the reader's.
pub fn load() -> Result<Vec<Loaded>, Vec<String>> {
    let mut problems = Vec::new();
    let files = check::load(&workspace_root().join(check::GOLDEN_V2), &mut problems);
    if problems.is_empty() {
        Ok(files)
    } else {
        Err(problems)
    }
}

/// Every case of `files`, in reading order, with every setup by id.
pub struct Cases<'a> {
    pub cases: Vec<&'a Case>,
    pub setups: BTreeMap<&'a str, &'a str>,
}

impl<'a> Cases<'a> {
    pub fn of(files: &'a [Loaded]) -> Cases<'a> {
        let mut cases = Vec::new();
        let mut setups = BTreeMap::new();
        for f in files {
            for item in &f.file.items {
                match item {
                    Item::Case(c) => cases.push(&**c),
                    Item::Setup(s) => {
                        setups.insert(s.id.as_str(), s.statements.as_str());
                    }
                    Item::Blank | Item::Comment(_) => {}
                }
            }
        }
        Cases { cases, setups }
    }
}

/// A parameter's type, from its written value.
fn param_type(v: &CValue) -> Result<Type, String> {
    match v {
        CValue::Typed(kind, _) => Type::parse(kind).map_err(|e| format!("{kind}: {e}")),
        CValue::Text(_) => Ok(Type::Text),
        CValue::Binary(_) => Ok(Type::Binary),
        CValue::Document(_) => Ok(Type::Document),
        other => Err(format!("{other} has no type of its own")),
    }
}

/// The step lines that bind one parameter.
fn bind_line(index: u32, v: &CValue) -> Result<String, String> {
    let ty = param_type(v)?;
    let d = hex(&ty.descriptor());
    let text = match v {
        CValue::Typed(_, t) | CValue::Text(t) | CValue::Document(t) => t.clone(),
        CValue::Binary(h) => {
            let bytes = unhex(&h.to_ascii_lowercase()).ok_or("bad binary")?;
            return Ok(format!(
                "bind {index} {d} {}",
                hex(&encode_value(&ty, &Value::Binary(bytes)).map_err(|e| e.to_string())?)
            ));
        }
        _ => unreachable!("param_type refused it"),
    };
    if by_text(&ty) {
        return Ok(format!("bindtext {index} {d} {}", hex(text.as_bytes())));
    }
    let value = Value::parse(&ty, &text).map_err(|e| format!("{ty} {text:?}: {e}"))?;
    let bytes = encode_value(&ty, &value).map_err(|e| e.to_string())?;
    Ok(format!("bind {index} {d} {}", hex(&bytes)))
}

/// The parameter index of a marker: `$<n>` or `?<n>`.
fn marker_index(m: &str) -> Result<u32, String> {
    m.strip_prefix('$')
        .or_else(|| m.strip_prefix('?'))
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| format!("parameter {m}: the C ABI binds by number ($1, ?1)"))
}

/// The step script of one run over `cases`, against a fresh database directory `dir`.
pub fn plan(cases: &Cases<'_>, mode: Mode, dir: &Path) -> Result<String, String> {
    let mut out = String::new();
    let _ = writeln!(out, "open {}", hex(dir.to_string_lossy().as_bytes()));
    let _ = writeln!(out, "mode {}", mode.name());
    let mut applied: BTreeSet<&str> = BTreeSet::new();
    for c in &cases.cases {
        let _ = writeln!(out, "case {} {}", c.id, c.connection());
        for g in &c.given {
            if !applied.insert(g.as_str()) {
                continue;
            }
            let text = cases
                .setups
                .get(g.as_str())
                .ok_or_else(|| format!("{}: given {g} names no setup", c.id))?;
            for st in text.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let _ = writeln!(out, "setup {LANG_CROSSQL} {}", hex(st.as_bytes()));
            }
        }
        let lang = if c.language() == "command" {
            LANG_COMMAND
        } else {
            LANG_CROSSQL
        };
        let _ = writeln!(out, "prepare {lang} {}", hex(c.query.as_bytes()));
        for (m, v) in &c.params {
            let line = bind_line(marker_index(m)?, v).map_err(|e| format!("{}: {e}", c.id))?;
            out.push_str(&line);
            out.push('\n');
        }
        out.push_str("run\n");
    }
    out.push_str("close\n");
    Ok(out)
}

/// A whole transcript: what a driver printed for each case.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Transcript {
    pub cases: Vec<TCase>,
}

fn text_field(s: &str) -> Result<String, String> {
    String::from_utf8(unhex(s).ok_or_else(|| format!("bad hex {s:?}"))?)
        .map_err(|_| format!("not UTF-8: {s:?}"))
}

impl Transcript {
    /// Reads a driver's output. Fails on any line it doesn't expect, with its line number.
    pub fn read(text: &str) -> Result<Transcript, String> {
        let mut t = Transcript::default();
        let mut cur: Option<TCase> = None;
        for (n, line) in text.lines().enumerate() {
            let fail = |m: &str| format!("transcript line {}: {m}: {line:?}", n + 1);
            let f: Vec<&str> = line.split(' ').collect();
            if let ["case", id] = f.as_slice() {
                if cur.is_some() {
                    return Err(fail("case before end"));
                }
                cur = Some(TCase {
                    id: (*id).into(),
                    ..TCase::default()
                });
                continue;
            }
            let c = cur.as_mut().ok_or_else(|| fail("outside a case"))?;
            match f.as_slice() {
                ["end"] => {
                    let c = cur.take().ok_or_else(|| fail("end outside a case"))?;
                    check_shape(&c).map_err(|m| fail(&m))?;
                    t.cases.push(c);
                }
                ["error", status, st, code, cq, span] => {
                    c.error = Some(TError {
                        status: status.parse().map_err(|_| fail("bad status"))?,
                        sqlstate: (*st).into(),
                        code: (*code).into(),
                        crossql_code: (*cq != "-").then(|| (*cq).to_string()),
                        span: (*span != "-").then(|| (*span).to_string()),
                        message: None,
                    });
                }
                ["batch"] => c.batches.push(TBatch {
                    columns: Vec::new(),
                    rows: Vec::new(),
                }),
                ["column", name, code, layout, d, graph, labels] => {
                    let b = c
                        .batches
                        .last_mut()
                        .ok_or_else(|| fail("column outside a batch"))?;
                    if !b.rows.is_empty() {
                        return Err(fail("column after a row"));
                    }
                    let labels = if *labels == "-" {
                        Vec::new()
                    } else {
                        labels
                            .split(',')
                            .map(text_field)
                            .collect::<Result<_, _>>()?
                    };
                    b.columns.push(TColumn {
                        name: text_field(name)?,
                        type_code: code.parse().map_err(|_| fail("bad type code"))?,
                        layout: layout.parse().map_err(|_| fail("bad layout"))?,
                        descriptor: unhex(d).ok_or_else(|| fail("bad descriptor"))?,
                        graph: text_field(graph)?,
                        labels,
                    });
                }
                ["row"] => c
                    .batches
                    .last_mut()
                    .ok_or_else(|| fail("row outside a batch"))?
                    .rows
                    .push(Vec::new()),
                ["text", s] => {
                    let last = c
                        .batches
                        .last_mut()
                        .and_then(|b| b.rows.last_mut())
                        .and_then(|r| r.last_mut());
                    match last {
                        Some(TValue::Bytes { text, .. }) if text.is_none() => {
                            *text = Some(text_field(s)?)
                        }
                        _ => return Err(fail("text without a value")),
                    }
                }
                _ => {
                    let v = match f.as_slice() {
                        ["null"] => TValue::Null,
                        ["value", b] => TValue::Bytes {
                            bytes: unhex(b).ok_or_else(|| fail("bad hex"))?,
                            text: None,
                        },
                        ["element", g, l, k] => TValue::Element {
                            graph: g.parse().map_err(|_| fail("bad graph id"))?,
                            label: l.parse().map_err(|_| fail("bad label id"))?,
                            key: unhex(k).ok_or_else(|| fail("bad key"))?,
                        },
                        _ => return Err(fail("unexpected line")),
                    };
                    c.batches
                        .last_mut()
                        .and_then(|b| b.rows.last_mut())
                        .ok_or_else(|| fail("value outside a row"))?
                        .push(v);
                }
            }
        }
        if cur.is_some() {
            return Err("transcript ends inside a case".into());
        }
        Ok(t)
    }
}

/// Every row of every batch has one value per column, and an error case has no batch.
fn check_shape(c: &TCase) -> Result<(), String> {
    if c.error.is_some() && !c.batches.is_empty() {
        return Err("a case with an error has batches".into());
    }
    for b in &c.batches {
        if b.columns.is_empty() {
            return Err("a batch with no column".into());
        }
        if let Some(r) = b.rows.iter().find(|r| r.len() != b.columns.len()) {
            return Err(format!(
                "a row has {} values for {} columns",
                r.len(),
                b.columns.len()
            ));
        }
    }
    Ok(())
}

/// Checks a whole run: every case in order, one transcript case each. Returns one problem per failing case.
pub fn compare(cases: &Cases<'_>, mode: Mode, t: &Transcript) -> Vec<String> {
    let mut problems = Vec::new();
    if t.cases.len() != cases.cases.len() {
        problems.push(format!(
            "{}: the transcript has {} cases, the corpus {}",
            mode.name(),
            t.cases.len(),
            cases.cases.len()
        ));
    }
    for (c, tc) in cases.cases.iter().zip(&t.cases) {
        if c.id != tc.id {
            problems.push(format!(
                "{}: case {} came back as {}",
                mode.name(),
                c.id,
                tc.id
            ));
            continue;
        }
        if let Err(m) = compare_case(c, tc) {
            problems.push(format!("{}: {}: {m}", mode.name(), c.id));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefixes_are_stripped() {
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\D:\a\crossdb\driver\conformance.c")),
            PathBuf::from(r"D:\a\crossdb\driver\conformance.c")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\server\share\crossdb")),
            PathBuf::from(r"\\server\share\crossdb")
        );
        assert_eq!(
            strip_verbatim(Path::new("/home/u/crossdb")),
            PathBuf::from("/home/u/crossdb")
        );
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(hex(&[]), "-");
        assert_eq!(hex(&[0, 0xab]), "00ab");
        assert_eq!(unhex("00ab"), Some(vec![0, 0xab]));
        assert_eq!(unhex("-"), Some(vec![]));
        assert_eq!(unhex("0"), None);
    }

    #[test]
    fn a_transcript_reads_batches_rows_and_text() {
        let t = Transcript::read(
            "case a\nbatch\ncolumn 7031 9 1 09 - -\ncolumn 7032 2 1 02 - -\nrow\nvalue 01\ntext 31\nnull\nrow\nvalue 02\ntext 32\nvalue 05\nend\ncase b\nerror -1 22023 InvalidArgument - -\nend\n",
        )
        .expect("reads");
        assert_eq!(t.cases.len(), 2);
        let b = &t.cases[0].batches[0];
        assert_eq!(b.columns[0].name, "p1");
        assert_eq!(b.rows.len(), 2);
        assert_eq!(
            b.rows[1],
            vec![
                TValue::Bytes {
                    bytes: vec![2],
                    text: Some("2".into())
                },
                TValue::Bytes {
                    bytes: vec![5],
                    text: None
                }
            ]
        );
        assert_eq!(t.cases[1].error.as_ref().map(|e| e.status), Some(-1));
    }

    #[test]
    fn a_bad_transcript_is_refused() {
        assert!(Transcript::read("end\n").is_err());
        assert!(Transcript::read("case a\n").is_err());
        assert!(Transcript::read("case a\nbatch\nend\n").is_err());
        assert!(Transcript::read("case a\nbatch\ncolumn 61 2 1 02 - -\nrow\nend\n").is_err());
    }

    #[test]
    fn the_corpus_plans_in_both_modes() {
        let files = load().expect("the abi cases read");
        let cases = Cases::of(&files);
        assert!(!cases.cases.is_empty());
        for mode in Mode::ALL {
            let script = plan(&cases, mode, Path::new("/tmp/x")).expect("plans");
            assert!(script.starts_with("open "));
            assert!(script.ends_with("close\n"));
            assert_eq!(script.matches("\nrun\n").count(), cases.cases.len());
        }
    }
}
