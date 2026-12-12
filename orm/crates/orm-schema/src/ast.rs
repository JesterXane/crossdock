//! The syntax tree a `.cxs` file parses into (wiki ORM-Schema-Format).
//!
//! Every node keeps where it was written as a [`Loc`]. Locations never take part in equality, so a tree parsed from
//! a file equals the tree parsed from its canonical print (`parse(print(x)) == x`).

use crate::Pos;

/// Where a node was written. Two locations always compare equal (see the module comment).
#[derive(Debug, Clone, Copy, Default)]
pub struct Loc(pub Pos);

impl PartialEq for Loc {
    fn eq(&self, _: &Loc) -> bool {
        true
    }
}

/// An identifier and where it was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Name {
    pub text: String,
    pub loc: Loc,
}

/// What comes before an item: its `//` comments, then its `///` doc lines.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lead {
    pub comments: Vec<String>,
    pub doc: Vec<String>,
}

/// A whole file.
#[derive(Debug, Clone, PartialEq)]
pub struct Schema {
    /// Comments before `format 1`.
    pub header: Vec<String>,
    pub format: u32,
    pub lead: Lead,
    pub name: Name,
    pub decls: Vec<Decl>,
    /// Comments after the last declaration.
    pub trailing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decl {
    Table(Table),
    Query(Query),
    Policy(Policy),
}

impl Decl {
    pub fn lead(&self) -> &Lead {
        match self {
            Decl::Table(t) => &t.lead,
            Decl::Query(q) => &q.lead,
            Decl::Policy(p) => &p.lead,
        }
    }

    pub fn name(&self) -> &Name {
        match self {
            Decl::Table(t) => &t.name,
            Decl::Query(q) => &q.name,
            Decl::Policy(p) => &p.name,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub lead: Lead,
    pub name: Name,
    pub members: Vec<Member>,
    /// Comments after the last member, before `}`.
    pub trailing: Vec<String>,
}

impl Table {
    pub fn columns(&self) -> impl Iterator<Item = &Column> {
        self.members.iter().filter_map(|m| match m {
            Member::Column(c) => Some(c),
            _ => None,
        })
    }

    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns().find(|c| c.name.text == name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Member {
    Column(Column),
    /// `key (a, b)`.
    Key {
        comments: Vec<String>,
        columns: Vec<Name>,
        loc: Loc,
    },
    /// `unique (a, b)`.
    Unique {
        comments: Vec<String>,
        columns: Vec<Name>,
        loc: Loc,
    },
    /// `(a, b) -> table (x, y)`.
    ForeignKey {
        comments: Vec<String>,
        columns: Vec<Name>,
        table: Name,
        targets: Vec<Name>,
        loc: Loc,
    },
    /// `fd a, b -> c, d`.
    Fd {
        comments: Vec<String>,
        from: Vec<Name>,
        to: Vec<Name>,
        loc: Loc,
    },
    /// `index name (a, b)`.
    Index {
        comments: Vec<String>,
        name: Name,
        columns: Vec<Name>,
    },
    /// `mvd a, b ->> c, d`.
    Mvd {
        comments: Vec<String>,
        from: Vec<Name>,
        to: Vec<Name>,
        loc: Loc,
    },
    /// `jd (a, b), (b, c)`: two or more components.
    Jd {
        comments: Vec<String>,
        parts: Vec<Vec<Name>>,
        loc: Loc,
    },
    /// ``check name `expr` ``: a CHECK constraint, its CrossQL expression kept verbatim.
    Check {
        comments: Vec<String>,
        name: Name,
        expr: QueryText,
    },
    /// `path name (a, b) [allow scan "reason"]`.
    Path {
        comments: Vec<String>,
        name: Name,
        columns: Vec<Name>,
        /// The scan exemption's reason (ORM 4, JAM-961 decision 12).
        allow_scan: Option<String>,
    },
}

impl Member {
    pub fn comments(&self) -> &[String] {
        match self {
            Member::Column(c) => &c.lead.comments,
            Member::Key { comments, .. }
            | Member::Unique { comments, .. }
            | Member::ForeignKey { comments, .. }
            | Member::Fd { comments, .. }
            | Member::Index { comments, .. }
            | Member::Mvd { comments, .. }
            | Member::Jd { comments, .. }
            | Member::Check { comments, .. }
            | Member::Path { comments, .. } => comments,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub lead: Lead,
    pub name: Name,
    pub ty: Type,
    pub ty_loc: Loc,
    pub nullable: bool,
    pub key: bool,
    pub unique: bool,
    /// `-> table.column`.
    pub references: Option<(Name, Name)>,
    pub collate: Option<String>,
    pub max: Option<i64>,
    pub fixed: Option<i64>,
    pub precision: Option<i64>,
    pub default: Option<Literal>,
    pub reason: Option<String>,
}

impl Column {
    /// The column's type in DB 23's canonical CrossQL names, with its length or precision option: the type the DDL
    /// declares (wiki ORM-Schema-Format, "Compilation") and the one a `default` must fit.
    pub fn crossql_type(&self) -> String {
        crossql_type(self.ty, self.max, self.fixed, self.precision)
    }

    /// A `text` or `binary` column named `*_list`, `*_csv` or `*_ids`: it looks like a list in one column, so it may
    /// carry an atomic reason (wiki ORM-Schema-Format, "Delimited-list names").
    pub fn is_list_like(&self) -> bool {
        matches!(self.ty, Type::Text | Type::Binary)
            && ["_list", "_csv", "_ids"]
                .iter()
                .any(|s| self.name.text.ends_with(s))
    }
}

/// DB 23's canonical column types (wiki ORM-Schema-Format, "Types").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Boolean,
    Int(u16),
    Uint(u16),
    Decimal(u8, u8),
    Float(u16),
    Text,
    Binary,
    Date,
    Time,
    TimeTz,
    Timestamp,
    TimestampTz,
    IntervalYearToMonth,
    IntervalDayToSecond,
    Uuid,
    Hierarchy,
    Node,
    Edge,
    Json,
    Document,
}

impl Type {
    /// The canonical lower-case name, as the printer writes it.
    pub fn name(self) -> String {
        match self {
            Type::Boolean => "boolean".into(),
            Type::Int(w) => format!("int{w}"),
            Type::Uint(w) => format!("uint{w}"),
            Type::Decimal(p, s) => format!("decimal({p}, {s})"),
            Type::Float(w) => format!("float{w}"),
            Type::Text => "text".into(),
            Type::Binary => "binary".into(),
            Type::Date => "date".into(),
            Type::Time => "time".into(),
            Type::TimeTz => "time with time zone".into(),
            Type::Timestamp => "timestamp".into(),
            Type::TimestampTz => "timestamp with time zone".into(),
            Type::IntervalYearToMonth => "interval year to month".into(),
            Type::IntervalDayToSecond => "interval day to second".into(),
            Type::Uuid => "uuid".into(),
            Type::Hierarchy => "hierarchy".into(),
            Type::Node => "node".into(),
            Type::Edge => "edge".into(),
            Type::Json => "json".into(),
            Type::Document => "document".into(),
        }
    }

    /// `json` and `document` columns need an atomic reason (rule 5).
    pub fn needs_reason(self) -> bool {
        matches!(self, Type::Json | Type::Document)
    }

    pub fn takes_precision(self) -> bool {
        matches!(
            self,
            Type::Time | Type::TimeTz | Type::Timestamp | Type::TimestampTz
        )
    }
}

/// A type in DB 23's canonical CrossQL names, with its length or precision option.
pub fn crossql_type(
    ty: Type,
    max: Option<i64>,
    fixed: Option<i64>,
    precision: Option<i64>,
) -> String {
    let p = |base: &str, tz: bool| -> String {
        let head = match precision {
            Some(p) => format!("{base}({p})"),
            None => base.to_string(),
        };
        if tz {
            format!("{head} WITH TIME ZONE")
        } else {
            head
        }
    };
    match ty {
        Type::Boolean => "BOOLEAN".into(),
        Type::Int(w) => format!("INT{w}"),
        Type::Uint(w) => format!("UINT{w}"),
        Type::Decimal(pr, s) => format!("DECIMAL({pr}, {s})"),
        Type::Float(w) => format!("FLOAT{w}"),
        Type::Text => match (max, fixed) {
            (Some(n), _) => format!("CHARACTER VARYING({n})"),
            (_, Some(n)) => format!("CHARACTER({n})"),
            _ => "TEXT".into(),
        },
        Type::Binary => match max {
            Some(n) => format!("BINARY VARYING({n})"),
            None => "BINARY".into(),
        },
        Type::Date => "DATE".into(),
        Type::Time => p("TIME", false),
        Type::TimeTz => p("TIME", true),
        Type::Timestamp => p("TIMESTAMP", false),
        Type::TimestampTz => p("TIMESTAMP", true),
        Type::IntervalYearToMonth => "INTERVAL YEAR TO MONTH".into(),
        Type::IntervalDayToSecond => "INTERVAL DAY TO SECOND".into(),
        Type::Uuid => "UUID".into(),
        Type::Hierarchy => "HIERARCHY".into(),
        Type::Node => "NODE".into(),
        Type::Edge => "EDGE".into(),
        Type::Json => "JSON".into(),
        Type::Document => "DOCUMENT".into(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Str(String),
    Int(i64),
    /// As written: an optional `-`, digits, `.`, digits.
    Dec(String),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub lead: Lead,
    pub name: Name,
    pub params: Vec<Param>,
    /// `returns t`: rows are tracked entities of `t` (ORM 4, JAM-961 decision 5).
    pub returns: Option<Name>,
    pub text: QueryText,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: Name,
    pub ty: Type,
    /// `type?`: the parameter accepts NULL (ORM 4, JAM-961 decision 6).
    pub nullable: bool,
}

/// CrossQL or predicate text, byte for byte, and where its opening backtick is.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryText {
    pub text: String,
    pub loc: Loc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Years,
    Months,
    Days,
    Hours,
    Minutes,
    Seconds,
}

impl Unit {
    pub fn word(self) -> &'static str {
        match self {
            Unit::Years => "years",
            Unit::Months => "months",
            Unit::Days => "days",
            Unit::Hours => "hours",
            Unit::Minutes => "minutes",
            Unit::Seconds => "seconds",
        }
    }

    pub fn from_word(w: &str) -> Option<Unit> {
        Some(match w {
            "years" => Unit::Years,
            "months" => Unit::Months,
            "days" => Unit::Days,
            "hours" => Unit::Hours,
            "minutes" => Unit::Minutes,
            "seconds" => Unit::Seconds,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Duration {
    pub count: i64,
    pub unit: Unit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verb {
    Read,
    Insert,
    Update,
    Delete,
}

impl Verb {
    pub fn word(self) -> &'static str {
        match self {
            Verb::Read => "read",
            Verb::Insert => "insert",
            Verb::Update => "update",
            Verb::Delete => "delete",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Partitioning {
    Range { column: Name, every: Duration },
    Hash { columns: Vec<Name>, into: i64 },
    List { column: Name },
}

#[derive(Debug, Clone, PartialEq)]
pub enum GraphPart {
    Node {
        comments: Vec<String>,
        table: Name,
        label: Name,
    },
    Edge {
        comments: Vec<String>,
        table: Name,
        from: Name,
        to: Name,
        label: Name,
    },
}

/// One of rule 6's declarative engine policies.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    pub lead: Lead,
    pub name: Name,
    pub kind: PolicyKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PolicyKind {
    Partition {
        table: Name,
        by: Partitioning,
    },
    Retain {
        table: Name,
        by: Name,
        keep: Duration,
    },
    Downsample {
        table: Name,
        by: Name,
        every: Duration,
        into: Name,
        text: QueryText,
    },
    RowSecurity {
        table: Name,
        verbs: Vec<Verb>,
        using: QueryText,
    },
    Mask {
        table: Name,
        column: Name,
        function: Name,
        args: Vec<Literal>,
    },
    Duality {
        text: QueryText,
    },
    Graph {
        parts: Vec<GraphPart>,
        trailing: Vec<String>,
    },
    Projection {
        text: QueryText,
    },
    Publication {
        tables: Vec<Name>,
    },
}

impl PolicyKind {
    /// The word a policy of this kind starts with.
    pub fn word(&self) -> &'static str {
        match self {
            PolicyKind::Partition { .. } => "partition",
            PolicyKind::Retain { .. } => "retain",
            PolicyKind::Downsample { .. } => "downsample",
            PolicyKind::RowSecurity { .. } => "row_security",
            PolicyKind::Mask { .. } => "mask",
            PolicyKind::Duality { .. } => "duality",
            PolicyKind::Graph { .. } => "graph",
            PolicyKind::Projection { .. } => "projection",
            PolicyKind::Publication { .. } => "publication",
        }
    }
}
