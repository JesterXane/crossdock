//! The built-in commands of `CROSSDB_LANG_COMMAND` (wiki CrossDB-C-ABI, "Built-in commands"): the ABI's test
//! surface, so that every part of it can be tested before CrossQL runs.

use crossdb_types::document::Document;
use crossdb_types::hierarchy::Hierarchy;
use crossdb_types::key::{KeyColumn, encode as key_encode};
use crossdb_types::ty::Type;
use crossdb_types::value::{GraphElement, Value};

use crate::abi::CROSSDB_BATCH_ROWS;
use crate::batch::ColumnSpec;
use crate::error::Failure;
use crate::value::Param;

/// The most rows `generate` makes.
pub const MAX_GENERATE_ROWS: u64 = 10_000_000;
/// The largest value `large` makes: 256 MiB.
pub const MAX_LARGE_BYTES: u64 = 268_435_456;
/// The longest `sleep`: one minute.
pub const MAX_SLEEP_MS: u64 = 60_000;

/// A parsed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `roundtrip $1 [$2 …]`: the parameter numbers, in order.
    Roundtrip(Vec<u32>),
    /// `generate <rows> [<batch rows>]`.
    Generate { rows: u64, batch: u32 },
    /// `kinds`.
    Kinds,
    /// `large <bytes>`.
    Large(u64),
    /// `panic` (false) or `panic shared` (true). Test hook.
    Panic { shared: bool },
    /// `sleep <ms>`. Test hook.
    Sleep(u64),
}

fn number(word: &str, what: &str, max: u64, min: u64) -> Result<u64, Failure> {
    let ok = !word.is_empty()
        && word.bytes().all(|b| b.is_ascii_digit())
        && (word.len() == 1 || !word.starts_with('0'));
    let n = if ok { word.parse::<u64>().ok() } else { None };
    match n {
        Some(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(Failure::invalid(format!(
            "{what} must be a whole number from {min} to {max}, not `{word}`"
        ))),
    }
}

/// Parses one command line.
pub fn parse(text: &str) -> Result<Command, Failure> {
    let words: Vec<&str> = text.split(' ').collect();
    if text.is_empty() || words.iter().any(|w| w.is_empty()) {
        return Err(Failure::invalid(
            "a command is a name, then arguments separated by single spaces, with no leading or trailing space",
        ));
    }
    let args = &words[1..];
    let command = match (words[0], args) {
        ("roundtrip", []) => {
            return Err(Failure::invalid(
                "roundtrip needs at least one parameter: roundtrip $1 [$2 …]",
            ));
        }
        ("roundtrip", params) => {
            let mut numbers = Vec::with_capacity(params.len());
            for p in params {
                let n = p
                    .strip_prefix('$')
                    .and_then(|d| number(d, "a parameter number", u32::MAX.into(), 1).ok())
                    .ok_or_else(|| {
                        Failure::invalid(format!(
                            "roundtrip takes parameters `$1`, `$2`, …, not `{p}`"
                        ))
                    })?;
                numbers.push(n as u32);
            }
            Command::Roundtrip(numbers)
        }
        ("generate", [rows]) => Command::Generate {
            rows: number(rows, "the row count", MAX_GENERATE_ROWS, 0)?,
            batch: CROSSDB_BATCH_ROWS,
        },
        ("generate", [rows, batch]) => Command::Generate {
            rows: number(rows, "the row count", MAX_GENERATE_ROWS, 0)?,
            batch: number(batch, "the batch row count", CROSSDB_BATCH_ROWS.into(), 1)? as u32,
        },
        ("kinds", []) => Command::Kinds,
        ("large", [bytes]) => Command::Large(number(bytes, "the byte count", MAX_LARGE_BYTES, 0)?),
        ("panic", []) => Command::Panic { shared: false },
        ("panic", ["shared"]) => Command::Panic { shared: true },
        ("sleep", [ms]) => Command::Sleep(number(
            ms,
            "the sleep time in milliseconds",
            MAX_SLEEP_MS,
            0,
        )?),
        ("generate" | "kinds" | "large" | "panic" | "sleep", _) => {
            return Err(Failure::invalid(format!(
                "wrong arguments for `{}`: {text}",
                words[0]
            )));
        }
        (name, _) => {
            return Err(Failure::invalid(format!(
                "unknown command `{name}`; the commands are roundtrip, generate, kinds, large, panic and sleep"
            )));
        }
    };
    Ok(command)
}

/// What running a command produces.
pub enum Produced {
    /// Nothing: no batch.
    Nothing,
    /// One batch: its columns and rows.
    Rows(Vec<ColumnSpec>, Vec<Vec<Option<Value>>>),
    /// `generate`'s rows, made a batch at a time.
    Generate { rows: u64, batch: u32 },
}

/// `generate`'s columns.
pub fn generate_columns() -> Vec<ColumnSpec> {
    vec![
        ColumnSpec::new("id", Type::Int64),
        ColumnSpec::new("label", Type::Text),
    ]
}

/// `generate`'s rows `from` (0-based) to `to`.
pub fn generate_rows(from: u64, to: u64) -> Vec<Vec<Option<Value>>> {
    (from..to)
        .map(|i| {
            vec![
                Some(Value::Int64(i as i64 + 1)),
                Some(Value::Text(format!("row-{}", i + 1))),
            ]
        })
        .collect()
}

fn element(label: u32, key: i64) -> GraphElement {
    let key = key_encode(&[KeyColumn::asc(Type::Int64)], &[Some(Value::Int64(key))])
        .expect("an INT64 key encodes");
    GraphElement {
        graph: 1,
        label,
        key,
    }
}

/// `kinds`: one column of each result-model kind, with model metadata; the `NODE` value repeats in row 2.
fn kinds() -> (Vec<ColumnSpec>, Vec<Vec<Option<Value>>>) {
    let alice = element(1, 1);
    let bob = element(1, 2);
    let knows = element(2, 1);
    let specs = vec![
        ColumnSpec::new("doc", Type::Document),
        ColumnSpec::new("place", Type::Hierarchy),
        ColumnSpec::new("who", Type::Node).graph("demo", &["Person"]),
        ColumnSpec::new("link", Type::Edge).graph("demo", &["Knows"]),
        ColumnSpec::new("route", Type::Path).graph("demo", &["Person", "Knows"]),
    ];
    let doc =
        Document::parse(r#"{"name": "Alice", "tags": ["a", "b"]}"#).expect("the document parses");
    let place = Hierarchy::new(vec![1, 3]).expect("the hierarchy is valid");
    let rows = vec![
        vec![
            Some(Value::Document(doc)),
            Some(Value::Hierarchy(place)),
            Some(Value::Node(alice.clone())),
            Some(Value::Edge(knows.clone())),
            Some(Value::Path(vec![alice.clone(), knows, bob])),
        ],
        vec![None, None, Some(Value::Node(alice)), None, None],
    ];
    (specs, rows)
}

impl Command {
    /// The parameter numbers the command reads.
    pub fn params(&self) -> &[u32] {
        match self {
            Command::Roundtrip(p) => p,
            _ => &[],
        }
    }

    /// Runs the command with the bound parameters (index 0 is `$1`). `shared` runs a closure inside the database's
    /// shared-code guard, for `panic shared`.
    pub fn run(
        &self,
        params: &[Option<Param>],
        shared: &dyn Fn(&dyn Fn()),
    ) -> Result<Produced, Failure> {
        let _ = shared;
        match self {
            Command::Roundtrip(numbers) => {
                let mut specs = Vec::with_capacity(numbers.len());
                let mut row = Vec::with_capacity(numbers.len());
                for &n in numbers {
                    let p = params
                        .get(n as usize - 1)
                        .and_then(Option::as_ref)
                        .ok_or_else(|| Failure::refused(format!("parameter ${n} is not bound")))?;
                    specs.push(ColumnSpec::new(format!("p{n}"), p.ty.clone()));
                    row.push(p.value.clone());
                }
                Ok(Produced::Rows(specs, vec![row]))
            }
            Command::Generate { rows, batch } => Ok(Produced::Generate {
                rows: *rows,
                batch: *batch,
            }),
            Command::Kinds => {
                let (specs, rows) = kinds();
                Ok(Produced::Rows(specs, rows))
            }
            Command::Large(bytes) => Ok(Produced::Rows(
                vec![ColumnSpec::new("blob", Type::Binary)],
                vec![vec![Some(Value::Binary(
                    (0..*bytes).map(|i| (i % 251) as u8).collect(),
                ))]],
            )),
            #[cfg(feature = "test-hooks")]
            Command::Panic { shared: false } => panic!("the `panic` test hook"),
            #[cfg(feature = "test-hooks")]
            Command::Panic { shared: true } => {
                shared(&|| panic!("the `panic shared` test hook"));
                unreachable!("the shared closure panics")
            }
            #[cfg(feature = "test-hooks")]
            Command::Sleep(ms) => {
                std::thread::sleep(std::time::Duration::from_millis(*ms));
                Ok(Produced::Nothing)
            }
            #[cfg(not(feature = "test-hooks"))]
            Command::Panic { .. } | Command::Sleep(_) => Err(Failure::unsupported(
                "the test hooks panic, panic shared and sleep are built only with the test-hooks feature",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::CROSSDB_INVALID_ARGUMENT;

    #[test]
    fn commands_parse() {
        assert_eq!(
            parse("roundtrip $1 $3").expect("ok"),
            Command::Roundtrip(vec![1, 3])
        );
        assert_eq!(
            parse("generate 10").expect("ok"),
            Command::Generate {
                rows: 10,
                batch: 4096
            }
        );
        assert_eq!(
            parse("generate 10 3").expect("ok"),
            Command::Generate { rows: 10, batch: 3 }
        );
        assert_eq!(parse("kinds").expect("ok"), Command::Kinds);
        assert_eq!(parse("large 0").expect("ok"), Command::Large(0));
        assert_eq!(
            parse("panic shared").expect("ok"),
            Command::Panic { shared: true }
        );
        assert_eq!(parse("sleep 5").expect("ok"), Command::Sleep(5));
    }

    #[test]
    fn bad_commands_are_invalid_arguments() {
        for bad in [
            "",
            " kinds",
            "kinds ",
            "kinds  x",
            "nope",
            "roundtrip",
            "roundtrip 1",
            "roundtrip $0",
            "generate",
            "generate 10000001",
            "generate 1 0",
            "generate 1 4097",
            "generate 01",
            "large -1",
            "panic x",
            "sleep 60001",
            "kinds extra",
        ] {
            assert_eq!(
                parse(bad).map_err(|f| f.status),
                Err(CROSSDB_INVALID_ARGUMENT),
                "`{bad}`"
            );
        }
    }

    #[test]
    fn roundtrip_needs_its_parameters_bound() {
        let c = parse("roundtrip $2").expect("parses");
        let none = |_: &dyn Fn()| {};
        let p = Param {
            ty: Type::Int32,
            value: Some(Value::Int32(4)),
        };
        assert!(c.run(&[Some(p.clone())], &none).is_err());
        match c.run(&[None, Some(p)], &none).expect("runs") {
            Produced::Rows(specs, rows) => {
                assert_eq!(specs[0].name, "p2");
                assert_eq!(rows, vec![vec![Some(Value::Int32(4))]]);
            }
            _ => panic!("one batch"),
        }
    }

    #[test]
    fn kinds_has_each_model_kind() {
        let (specs, rows) = kinds();
        let types: Vec<String> = specs.iter().map(|s| s.ty.to_string()).collect();
        assert_eq!(types, ["DOCUMENT", "HIERARCHY", "NODE", "EDGE", "PATH"]);
        assert_eq!(rows[0][2], rows[1][2]);
        let b = crate::batch::build(&specs, &rows, None).expect("builds");
        assert_eq!(b.header().node_count, 1);
        assert_eq!(b.header().edge_count, 1);
    }
}
