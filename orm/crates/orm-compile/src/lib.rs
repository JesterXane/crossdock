//! `orm-compile`: the schema compiler of Crossdock's ORM (ORM 3, JAM-960), written with the standard library only.
//!
//! It reads a schema file that `orm-schema` accepted, builds its [`Model`], checks CLAUDE.md rules 5 and 6, and
//! emits the file's CrossQL DDL with rule 5's declarations (wiki ORM-Schema-Format, "Compilation"; the clauses are on
//! CrossDB-CrossQL-Reference, "Rule 5 declarations"). Like the parser, it stops at the first error, in file order.
//!
//! - [`build`] turns the tree into the model and runs rule 5's checks, table by table;
//! - [`policy`] runs rule 6's structure checks;
//! - [`ddl`] writes the DDL; [`dump`](mod@dump) writes the model as text for the golden files.
#![forbid(unsafe_code)]

pub mod build;
pub mod ddl;
pub mod deps;
pub mod dump;
pub mod model;
pub mod policy;
pub mod reserved;

pub use model::Model;
pub use orm_schema::Pos;

use std::fmt;

/// The stable error codes (wiki ORM-Schema-Format, "Compilation", "Errors"), each with the rule it enforces.
pub mod code {
    pub const DELIMITED_LIST: &str = "delimited-list";
    pub const BAD_FOREIGN_KEY: &str = "bad-foreign-key";
    pub const FD_TRIVIAL: &str = "fd-trivial";
    pub const NOT_BCNF: &str = "not-bcnf";
    pub const UNDECLARED_KEY: &str = "undeclared-key";
    pub const MVD_TRIVIAL: &str = "mvd-trivial";
    pub const NOT_4NF: &str = "not-4nf";
    pub const JD_COVER: &str = "jd-cover";
    pub const JD_TRIVIAL: &str = "jd-trivial";
    pub const NOT_5NF: &str = "not-5nf";
    pub const INDEX_NAME: &str = "index-name";
    pub const BAD_POLICY: &str = "bad-policy";

    /// Every code and its rule, in the wiki's order.
    pub const ALL: [(&str, u8); 12] = [
        (DELIMITED_LIST, 5),
        (BAD_FOREIGN_KEY, 5),
        (FD_TRIVIAL, 5),
        (NOT_BCNF, 5),
        (UNDECLARED_KEY, 5),
        (MVD_TRIVIAL, 5),
        (NOT_4NF, 5),
        (JD_COVER, 5),
        (JD_TRIVIAL, 5),
        (NOT_5NF, 5),
        (INDEX_NAME, 5),
        (BAD_POLICY, 6),
    ];

    /// The rule a code enforces.
    pub fn rule(code: &str) -> u8 {
        ALL.iter()
            .find(|(c, _)| *c == code)
            .map(|(_, r)| *r)
            .expect("a compiler code")
    }
}

/// The first rule 5 or rule 6 violation found in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    /// The CLAUDE.md rule the code enforces: 5 or 6.
    pub rule: u8,
    pub pos: Pos,
    pub message: String,
}

impl Error {
    pub fn new(code: &'static str, pos: Pos, message: impl Into<String>) -> Error {
        Error {
            code,
            rule: code::rule(code),
            pos,
            message: message.into(),
        }
    }

    /// `<file>:<line>:<column>: error[<code>] (rule <n>): <message>`.
    pub fn located(&self, file: &str) -> String {
        format!(
            "{file}:{}: error[{}] (rule {}): {}",
            self.pos, self.code, self.rule, self.message
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: error[{}] (rule {}): {}",
            self.pos, self.code, self.rule, self.message
        )
    }
}

impl std::error::Error for Error {}

/// Why a file was refused: by the parser (the schema language's own rules) or by the compiler (rules 5 and 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Parse(orm_schema::Error),
    Compile(Error),
}

impl Refusal {
    /// The one-line report a tool prints, located in `file`.
    pub fn located(&self, file: &str) -> String {
        match self {
            Refusal::Parse(e) => e.located(file),
            Refusal::Compile(e) => e.located(file),
        }
    }
}

/// Compiles a parsed schema: builds the model and checks rules 5 and 6.
pub fn compile(schema: &orm_schema::Schema) -> Result<Model, Error> {
    let model = build::build(schema)?;
    policy::check(schema, &model)?;
    Ok(model)
}

/// Reads and compiles a `.cxs` file's bytes.
pub fn compile_source(src: &[u8]) -> Result<Model, Refusal> {
    let schema = orm_schema::read(src).map_err(Refusal::Parse)?;
    compile(&schema).map_err(Refusal::Compile)
}
