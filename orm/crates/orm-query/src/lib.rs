//! ORM 4 (JAM-961): checks every CrossQL text in a schema file with CrossDB's own parser, binder and planner, and
//! gives each declared query its typed signature (wiki ORM-Schema-Format, "Query checking").
//!
//! [`check`] runs the steps in order and stops at the first error, in file order:
//!
//! 1. the file is compiled with `orm-compile`;
//! 2. its DDL, with bare table names, is bound into a catalog ([`ddl`]); CHECK expressions bind here;
//! 3. each declared query is parsed, its parameters checked, bound, its `returns` checked, planned under
//!    `SCAN POLICY FORBID` and given a signature ([`query`]);
//! 4. each policy text is bound and checked against its restricted language ([`policy`]).
//!
//! The signatures have one canonical text form, `orm-query/1` ([`dump`]).
//!
//! CrossDB's parser needs up to 4 MiB of stack (wiki CrossDB-CrossQL-Reference, "Stack"), so callers run the checker
//! on a thread with at least that much, as the tests and the demo do.

#![forbid(unsafe_code)]

pub mod ddl;
pub mod dump;
pub mod dynamic;
pub mod origin;
pub mod policy;
pub mod query;
pub mod render;
pub mod text;

use std::fmt;

use crossdb_catalog::MemoryCatalog;
use orm_compile::Model;
use orm_schema::ast::{Decl, Member};
use orm_schema::{Pos, Schema};

pub use dump::dump;
pub use dynamic::{Cmp, Dir, Dynamic};

/// The error codes (wiki ORM-Schema-Format, "Query checking", "Errors"; decisions 14 and 23).
pub mod code {
    pub const CHECK_BIND: &str = "check-bind";
    pub const DDL_BIND: &str = "ddl-bind";
    pub const QUERY_SYNTAX: &str = "query-syntax";
    pub const QUERY_KIND: &str = "query-kind";
    pub const QUERY_PARAMS: &str = "query-params";
    pub const QUERY_BIND: &str = "query-bind";
    pub const QUERY_RETURNS: &str = "query-returns";
    pub const QUERY_SCAN: &str = "query-scan";
    pub const QUERY_PLAN: &str = "query-plan";
    pub const POLICY_RESTRICTED: &str = "policy-restricted";

    /// Every code, in the order of the wiki's table.
    pub const ALL: &[&str] = &[
        CHECK_BIND,
        DDL_BIND,
        QUERY_SYNTAX,
        QUERY_KIND,
        QUERY_PARAMS,
        QUERY_BIND,
        QUERY_RETURNS,
        QUERY_SCAN,
        QUERY_PLAN,
        POLICY_RESTRICTED,
    ];
}

/// A checker error: its code, the CrossQL code that caused it if any, where it is in the schema file, and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    /// The CrossQL catalogue code (`CQ-NAME-0002`), when CrossDB refused the text.
    pub crossql: Option<String>,
    pub pos: Pos,
    pub message: String,
}

impl Error {
    pub fn new(code: &'static str, pos: Pos, message: impl Into<String>) -> Error {
        Error {
            code,
            crossql: None,
            pos,
            message: message.into(),
        }
    }

    pub fn crossql(
        code: &'static str,
        crossql: &str,
        pos: Pos,
        message: impl Into<String>,
    ) -> Error {
        Error {
            code,
            crossql: Some(crossql.to_string()),
            pos,
            message: message.into(),
        }
    }

    /// `pim.cxs:42:20: error[query-bind] (CQ-NAME-0002): message`. A `policy-restricted` error with no CrossQL code
    /// names rule 6.
    pub fn located(&self, file: &str) -> String {
        let tag = match (&self.crossql, self.code) {
            (Some(c), _) => format!(" ({c})"),
            (None, code::POLICY_RESTRICTED) => " (rule 6)".to_string(),
            (None, _) => String::new(),
        };
        format!(
            "{file}:{}: error[{}]{tag}: {}",
            self.pos, self.code, self.message
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.located("<schema>"))
    }
}

/// Why a file was refused: by the parser, the compiler or the checker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Compile(orm_compile::Refusal),
    Check(Error),
}

impl Refusal {
    pub fn located(&self, file: &str) -> String {
        match self {
            Refusal::Compile(r) => r.located(file),
            Refusal::Check(e) => e.located(file),
        }
    }

    /// The error's code, whichever stage refused the file.
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::Compile(orm_compile::Refusal::Parse(e)) => e.code,
            Refusal::Compile(orm_compile::Refusal::Compile(e)) => e.code,
            Refusal::Check(e) => e.code,
        }
    }

    /// The error's position, whichever stage refused the file.
    pub fn pos(&self) -> Pos {
        match self {
            Refusal::Compile(orm_compile::Refusal::Parse(e)) => e.pos,
            Refusal::Compile(orm_compile::Refusal::Compile(e)) => e.pos,
            Refusal::Check(e) => e.pos,
        }
    }
}

/// A statement kind (wiki: "Signatures").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    Query,
    Insert,
    Update,
    Delete,
    Merge,
}

impl StatementKind {
    pub fn word(self) -> &'static str {
        match self {
            StatementKind::Query => "query",
            StatementKind::Insert => "insert",
            StatementKind::Update => "update",
            StatementKind::Delete => "delete",
            StatementKind::Merge => "merge",
        }
    }
}

/// How a declared query's rows come back (decision 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rows {
    /// Tracked entities of this table (`returns t`).
    Entity(String),
    /// Read-only views.
    View,
    /// A data change returns no rows.
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamSig {
    pub name: String,
    /// The canonical CrossQL type name.
    pub ty: crossdb_types::ty::Type,
    pub nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSig {
    /// `None` for a column with no name (`SELECT 1 + 1`).
    pub name: Option<String>,
    pub ty: crossdb_types::ty::Type,
    pub nullable: bool,
    /// A collation other than the default.
    pub collation: Option<String>,
}

/// One read the plan makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadSig {
    /// The table, as the text names it (no schema).
    pub table: String,
    /// `index-seek`, `index-range` or `full-scan`.
    pub access: &'static str,
    /// The index or key read; a full scan through an exempt path names none.
    pub index: Option<String>,
    pub columns: Vec<String>,
    /// The exempt path a full scan reads through.
    pub exempt: Option<String>,
}

/// A declared query's typed signature (wiki: "Signatures").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuerySig {
    pub name: String,
    pub pos: Pos,
    pub statement: StatementKind,
    pub rows: Rows,
    pub params: Vec<ParamSig>,
    pub columns: Vec<ColumnSig>,
    pub reads: Vec<ReadSig>,
    /// The statement as CrossDB receives it at run time, with each table name schema-qualified.
    pub run: String,
}

/// A CHECK expression's signature: its result type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckSig {
    pub table: String,
    pub name: String,
    pub pos: Pos,
    pub ty: crossdb_types::ty::Type,
}

/// A policy text's signature: its type (`row_security`) or its result columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicySig {
    /// The policy's kind word (`row_security`, `projection`, `duality`, `downsample`).
    pub kind: &'static str,
    pub name: String,
    pub pos: Pos,
    pub ty: Option<crossdb_types::ty::Type>,
    pub columns: Vec<ColumnSig>,
}

/// One checked text, in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Query(QuerySig),
    Check(CheckSig),
    Policy(PolicySig),
}

/// Every signature of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signatures {
    pub schema: String,
    pub items: Vec<Item>,
}

impl Signatures {
    pub fn queries(&self) -> impl Iterator<Item = &QuerySig> {
        self.items.iter().filter_map(|i| match i {
            Item::Query(q) => Some(q),
            _ => None,
        })
    }

    pub fn query(&self, name: &str) -> Option<&QuerySig> {
        self.queries().find(|q| q.name == name)
    }
}

/// A checked file: what later stages need.
#[derive(Debug, Clone)]
pub struct Checked {
    pub schema: Schema,
    pub model: Model,
    /// The catalog with bare table names, which the file's texts bind against.
    pub catalog: MemoryCatalog,
    /// The catalog with schema-qualified names, which run texts bind against.
    pub qualified: MemoryCatalog,
    pub signatures: Signatures,
}

/// Reads, compiles and checks a schema file's bytes.
pub fn check_source(src: &[u8]) -> Result<Checked, Refusal> {
    let schema =
        orm_schema::read(src).map_err(|e| Refusal::Compile(orm_compile::Refusal::Parse(e)))?;
    check(schema)
}

/// Compiles and checks a parsed schema file.
pub fn check(schema: Schema) -> Result<Checked, Refusal> {
    let model = orm_compile::compile(&schema)
        .map_err(|e| Refusal::Compile(orm_compile::Refusal::Compile(e)))?;
    let catalog = ddl::bind(&schema, &model, false).map_err(Refusal::Check)?;
    let qualified = ddl::bind(&schema, &model, true).map_err(Refusal::Check)?;
    let cx = query::Context {
        schema: &schema,
        model: &model,
        catalog: &catalog,
    };
    let mut items = Vec::new();
    for d in &schema.decls {
        match d {
            Decl::Table(t) => {
                for m in &t.members {
                    if let Member::Check { name, expr, .. } = m {
                        items.push(Item::Check(
                            policy::check_expr(&cx, t, name, expr).map_err(Refusal::Check)?,
                        ));
                    }
                }
            }
            Decl::Query(q) => {
                items.push(Item::Query(query::check(&cx, q).map_err(Refusal::Check)?))
            }
            Decl::Policy(p) => {
                if let Some(sig) = policy::check(&cx, p).map_err(Refusal::Check)? {
                    items.push(Item::Policy(sig));
                }
            }
        }
    }
    let signatures = Signatures {
        schema: model.schema.clone(),
        items,
    };
    Ok(Checked {
        schema,
        model,
        catalog,
        qualified,
        signatures,
    })
}
