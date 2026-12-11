//! The operators (wiki CrossDB-IR-Text-Format, "Operator catalogue"). Each node holds one [`Op`] and its input
//! node ids; the op's fields refer to columns and expressions by id.

use crate::id::{ColId, ColSet, ExprId};
use crossdb_types::ty::Type;
use std::fmt;

/// A qualified name: a table, index, graph or schema. Printed with `.` between parts; a part that isn't a plain
/// lowercase identifier is printed in double quotes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QName(pub Vec<String>);

impl QName {
    /// A name from its parts.
    pub fn new(parts: &[&str]) -> QName {
        QName(parts.iter().map(|p| (*p).to_owned()).collect())
    }
}

/// Whether `s` prints without quotes: a lowercase ASCII letter or `_`, then lowercase letters, digits and `_`.
pub fn is_plain_ident(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Writes `s` as an identifier: plain, or in double quotes with `""` for a quote.
pub fn write_ident(out: &mut String, s: &str) {
    if is_plain_ident(s) {
        out.push_str(s);
    } else {
        write_dquoted(out, s);
    }
}

/// Writes `s` in double quotes with `""` for a quote.
pub fn write_dquoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        if c == '"' {
            out.push('"');
        }
        out.push(c);
    }
    out.push('"');
}

/// Writes `s` in single quotes with `''` for a quote.
pub fn write_squoted(out: &mut String, s: &str) {
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push('\'');
        }
        out.push(c);
    }
    out.push('\'');
}

impl fmt::Display for QName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = String::new();
        for (i, p) in self.0.iter().enumerate() {
            if i > 0 {
                s.push('.');
            }
            write_ident(&mut s, p);
        }
        f.write_str(&s)
    }
}

/// A sort key: `#a asc nulls-last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SortKey {
    pub col: ColId,
    pub desc: bool,
    pub nulls_first: bool,
}

/// A projected column: `#a` passed through, or `#b := expr` defined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutItem {
    pub col: ColId,
    pub expr: Option<ExprId>,
}

/// An aggregate call in `aggs(…)` or `cells(…)`: `#x := sum(#3) distinct filter(e) order(…)`.
#[derive(Clone, Debug, PartialEq)]
pub struct AggCall {
    pub col: ColId,
    pub func: String,
    pub args: Vec<ExprId>,
    pub distinct: bool,
    pub filter: Option<ExprId>,
    pub order: Vec<SortKey>,
}

/// A window function call: `#x := rank() over(partition(…) order(…) frame('…'))`.
#[derive(Clone, Debug, PartialEq)]
pub struct WinCall {
    pub col: ColId,
    pub func: String,
    pub args: Vec<ExprId>,
    pub partition: Vec<ColId>,
    pub order: Vec<SortKey>,
    /// The frame clause, in CrossQL's text (`ROWS BETWEEN 1 PRECEDING AND CURRENT ROW`).
    pub frame: Option<String>,
}

/// A column mapping of a set operation or `Choose`: one source column per input, and the target it defines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetMap {
    pub sources: Vec<ColId>,
    pub target: ColId,
}

/// A pivot cell: the value of the `for` column and the aggregate that fills the cell.
#[derive(Clone, Debug, PartialEq)]
pub struct PivotCell {
    pub value: ExprId,
    pub agg: AggCall,
}

/// One `WHEN` clause of `Merge`.
#[derive(Clone, Debug, PartialEq)]
pub struct MergeWhen {
    pub matched: bool,
    pub cond: Option<ExprId>,
    pub action: MergeAction,
}

/// What a `Merge` clause does.
#[derive(Clone, Debug, PartialEq)]
pub enum MergeAction {
    Update(Vec<(String, ExprId)>),
    Delete,
    Insert(Vec<(String, ExprId)>),
}

macro_rules! word_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),+ }

        impl $name {
            /// The printed word.
            pub fn word(self) -> &'static str {
                match self { $($name::$variant => $word),+ }
            }

            /// The value a printed word means.
            pub fn from_word(w: &str) -> Option<$name> {
                match w { $($word => Some($name::$variant),)+ _ => None }
            }
        }
    };
}

word_enum!(
    /// `Join`'s `kind`.
    JoinKind { Inner = "inner", Left = "left", Right = "right", Full = "full", Cross = "cross", Semi = "semi", Anti = "anti" }
);
word_enum!(
    /// `Apply`'s `kind`.
    ApplyKind { Inner = "inner", Left = "left", Semi = "semi", Anti = "anti", Scalar = "scalar" }
);
word_enum!(
    /// `SetOp`'s `kind`.
    SetKind { Union = "union", Intersect = "intersect", Except = "except" }
);
word_enum!(
    /// `Sample`'s `method`.
    SampleMethod { Bernoulli = "bernoulli", System = "system" }
);
word_enum!(
    /// What a `Match` variable binds.
    VarKind { Node = "node", Edge = "edge", Path = "path" }
);
word_enum!(
    /// A GQL path mode.
    PathMode { Walk = "walk", Trail = "trail", Acyclic = "acyclic", Simple = "simple" }
);
word_enum!(
    /// An edge direction in `Expand` and `PathSearch`.
    Direction { Out = "out", In = "in", Any = "any" }
);
word_enum!(
    /// How `GapFill` fills a column.
    FillMode { Locf = "locf", Null = "null" }
);
word_enum!(
    /// `CreateTable`'s `on-commit`.
    OnCommit { Preserve = "preserve", Delete = "delete" }
);
word_enum!(
    /// `Transaction`'s `action`.
    TxnAction { Start = "start", Commit = "commit", Rollback = "rollback", Savepoint = "savepoint", Release = "release", Set = "set" }
);
word_enum!(
    /// `Transaction`'s `access`.
    Access { ReadOnly = "read-only", ReadWrite = "read-write" }
);
word_enum!(
    /// `Session`'s `action`.
    SessionAction { Set = "set", Reset = "reset", Close = "close" }
);

/// `PathSearch`'s `select`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathSelect {
    All,
    Any,
    Shortest(u32),
}

/// One IR operator and its fields. The node's inputs are kept beside it in the arena.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    // Relational.
    Scan {
        table: QName,
        cols: Vec<ColId>,
        rowid: Option<ColId>,
        keys: Vec<ColSet>,
        fds: Vec<(ColSet, ColSet)>,
    },
    Values {
        cols: Vec<ColId>,
        rows: Vec<Vec<ExprId>>,
    },
    Filter {
        pred: ExprId,
    },
    Project {
        out: Vec<OutItem>,
    },
    Join {
        kind: JoinKind,
        on: Option<ExprId>,
    },
    Apply {
        kind: ApplyKind,
        params: Vec<ColId>,
        out: Option<ColId>,
    },
    Aggregate {
        group: Vec<ColId>,
        sets: Option<Vec<Vec<ColId>>>,
        grouping: Option<ColId>,
        aggs: Vec<AggCall>,
    },
    Window {
        funcs: Vec<WinCall>,
    },
    Sort {
        keys: Vec<SortKey>,
    },
    Limit {
        count: Option<ExprId>,
        offset: Option<ExprId>,
        ties: bool,
    },
    Distinct {
        on: Option<Vec<ColId>>,
    },
    SetOp {
        kind: SetKind,
        all: bool,
        map: Vec<SetMap>,
    },
    RecursiveUnion {
        all: bool,
        work: Vec<ColId>,
        map: Vec<SetMap>,
        search: Option<String>,
        cycle: Option<String>,
    },
    WorkTable {
        cols: Vec<ColId>,
    },
    Sample {
        method: SampleMethod,
        percent: ExprId,
        seed: Option<ExprId>,
    },
    Pivot {
        group: Vec<ColId>,
        pivot: ColId,
        cells: Vec<PivotCell>,
    },
    Unpivot {
        cols: Vec<ColId>,
        value: ColId,
        name: ColId,
        include_nulls: bool,
    },
    MatchRecognize {
        partition: Vec<ColId>,
        order: Vec<SortKey>,
        measures: Vec<(ColId, String)>,
        all_rows: bool,
        skip: String,
        pattern: String,
        define: Vec<(String, String)>,
    },
    Assert {
        cond: ExprId,
        payload: Vec<ExprId>,
    },
    Choose {
        when: Vec<ExprId>,
        map: Vec<SetMap>,
    },
    // Graph.
    Match {
        graph: QName,
        pattern: String,
        vars: Vec<(ColId, VarKind)>,
        mode: Option<PathMode>,
        optional: bool,
    },
    Expand {
        graph: QName,
        from: ColId,
        label: String,
        dir: Direction,
        to: ColId,
        via: Option<ColId>,
    },
    PathSearch {
        graph: QName,
        from: ColId,
        label: String,
        dir: Direction,
        min_hops: u32,
        max_hops: Option<u32>,
        mode: PathMode,
        select: PathSelect,
        to: ColId,
        path: ColId,
    },
    WcojJoin {
        vars: Vec<ColId>,
        order: Vec<ColId>,
    },
    // Documents, hierarchies, search, time series.
    DocNavigate {
        src: ColId,
        path: String,
        strict: bool,
        ty: Option<Type>,
        out: ColId,
    },
    Unnest {
        src: ExprId,
        elem: ColId,
        ordinality: Option<ColId>,
        outer: bool,
    },
    TreeDescendants {
        src: ColId,
        out: ColId,
        depth: Option<ColId>,
        max: Option<ExprId>,
        inclusive: bool,
    },
    TreeAncestors {
        src: ColId,
        out: ColId,
        depth: Option<ColId>,
        max: Option<ExprId>,
        inclusive: bool,
    },
    TopKByScore {
        score: ExprId,
        k: ExprId,
        out: ColId,
    },
    AsOf {
        at: ExprId,
    },
    TimeBucket {
        src: ColId,
        width: ExprId,
        origin: Option<ExprId>,
        out: ColId,
    },
    GapFill {
        bucket: ColId,
        from: ExprId,
        to: ExprId,
        width: ExprId,
        partition: Vec<ColId>,
        fill: Vec<(ColId, FillMode)>,
    },
    // Data change.
    Insert {
        table: QName,
        map: Vec<(ColId, String)>,
        returning: Vec<OutItem>,
    },
    Update {
        table: QName,
        rowid: ColId,
        set: Vec<(String, ExprId)>,
        returning: Vec<OutItem>,
    },
    Delete {
        table: QName,
        rowid: ColId,
        returning: Vec<OutItem>,
    },
    Merge {
        table: QName,
        rowid: ColId,
        on: ExprId,
        when: Vec<MergeWhen>,
        returning: Vec<OutItem>,
    },
    Truncate {
        tables: Vec<QName>,
    },
    Export {
        path: ExprId,
        format: String,
        compression: Option<String>,
        overwrite: bool,
    },
    // Schema, transactions, sessions.
    CreateTable {
        table: QName,
        temporary: bool,
        replace: bool,
        if_not_exists: bool,
        on_commit: Option<OnCommit>,
        columns: Vec<String>,
        constraints: Vec<String>,
    },
    AlterTable {
        table: QName,
        actions: Vec<String>,
    },
    DropTable {
        name: QName,
        if_exists: bool,
        cascade: bool,
    },
    DropIndex {
        name: QName,
        if_exists: bool,
        cascade: bool,
    },
    DropPropertyGraph {
        name: QName,
        if_exists: bool,
        cascade: bool,
    },
    DropSchema {
        name: QName,
        if_exists: bool,
        cascade: bool,
    },
    CreateIndex {
        name: QName,
        table: QName,
        keys: Vec<String>,
        unique: bool,
        include: Vec<String>,
        filter: Option<String>,
    },
    CreatePropertyGraph {
        name: QName,
        nodes: Vec<String>,
        edges: Vec<String>,
    },
    CreateSchema {
        name: QName,
        if_not_exists: bool,
    },
    Transaction {
        action: TxnAction,
        name: Option<String>,
        isolation: Option<String>,
        access: Option<Access>,
        chain: bool,
    },
    Session {
        action: SessionAction,
        item: Option<String>,
        value: Option<ExprId>,
    },
}

/// How many inputs an operator takes: `(min, max)`, `max` of `None` meaning any number.
pub type Arity = (usize, Option<usize>);

impl Op {
    /// The printed operator name.
    pub fn name(&self) -> &'static str {
        match self {
            Op::Scan { .. } => "Scan",
            Op::Values { .. } => "Values",
            Op::Filter { .. } => "Filter",
            Op::Project { .. } => "Project",
            Op::Join { .. } => "Join",
            Op::Apply { .. } => "Apply",
            Op::Aggregate { .. } => "Aggregate",
            Op::Window { .. } => "Window",
            Op::Sort { .. } => "Sort",
            Op::Limit { .. } => "Limit",
            Op::Distinct { .. } => "Distinct",
            Op::SetOp { .. } => "SetOp",
            Op::RecursiveUnion { .. } => "RecursiveUnion",
            Op::WorkTable { .. } => "WorkTable",
            Op::Sample { .. } => "Sample",
            Op::Pivot { .. } => "Pivot",
            Op::Unpivot { .. } => "Unpivot",
            Op::MatchRecognize { .. } => "MatchRecognize",
            Op::Assert { .. } => "Assert",
            Op::Choose { .. } => "Choose",
            Op::Match { .. } => "Match",
            Op::Expand { .. } => "Expand",
            Op::PathSearch { .. } => "PathSearch",
            Op::WcojJoin { .. } => "WcojJoin",
            Op::DocNavigate { .. } => "DocNavigate",
            Op::Unnest { .. } => "Unnest",
            Op::TreeDescendants { .. } => "TreeDescendants",
            Op::TreeAncestors { .. } => "TreeAncestors",
            Op::TopKByScore { .. } => "TopKByScore",
            Op::AsOf { .. } => "AsOf",
            Op::TimeBucket { .. } => "TimeBucket",
            Op::GapFill { .. } => "GapFill",
            Op::Insert { .. } => "Insert",
            Op::Update { .. } => "Update",
            Op::Delete { .. } => "Delete",
            Op::Merge { .. } => "Merge",
            Op::Truncate { .. } => "Truncate",
            Op::Export { .. } => "Export",
            Op::CreateTable { .. } => "CreateTable",
            Op::AlterTable { .. } => "AlterTable",
            Op::DropTable { .. } => "DropTable",
            Op::DropIndex { .. } => "DropIndex",
            Op::DropPropertyGraph { .. } => "DropPropertyGraph",
            Op::DropSchema { .. } => "DropSchema",
            Op::CreateIndex { .. } => "CreateIndex",
            Op::CreatePropertyGraph { .. } => "CreatePropertyGraph",
            Op::CreateSchema { .. } => "CreateSchema",
            Op::Transaction { .. } => "Transaction",
            Op::Session { .. } => "Session",
        }
    }

    /// Every operator name, in catalogue order.
    pub const NAMES: [&'static str; 49] = [
        "Scan",
        "Values",
        "Filter",
        "Project",
        "Join",
        "Apply",
        "Aggregate",
        "Window",
        "Sort",
        "Limit",
        "Distinct",
        "SetOp",
        "RecursiveUnion",
        "WorkTable",
        "Sample",
        "Pivot",
        "Unpivot",
        "MatchRecognize",
        "Assert",
        "Choose",
        "Match",
        "Expand",
        "PathSearch",
        "WcojJoin",
        "DocNavigate",
        "Unnest",
        "TreeDescendants",
        "TreeAncestors",
        "TopKByScore",
        "AsOf",
        "TimeBucket",
        "GapFill",
        "Insert",
        "Update",
        "Delete",
        "Merge",
        "Truncate",
        "Export",
        "CreateTable",
        "AlterTable",
        "DropTable",
        "DropIndex",
        "DropPropertyGraph",
        "DropSchema",
        "CreateIndex",
        "CreatePropertyGraph",
        "CreateSchema",
        "Transaction",
        "Session",
    ];

    /// The number of inputs the operator takes.
    pub fn arity(&self) -> Arity {
        match self {
            Op::Scan { .. }
            | Op::Values { .. }
            | Op::WorkTable { .. }
            | Op::Truncate { .. }
            | Op::AlterTable { .. }
            | Op::DropTable { .. }
            | Op::DropIndex { .. }
            | Op::DropPropertyGraph { .. }
            | Op::DropSchema { .. }
            | Op::CreateIndex { .. }
            | Op::CreatePropertyGraph { .. }
            | Op::CreateSchema { .. }
            | Op::Transaction { .. }
            | Op::Session { .. } => (0, Some(0)),
            Op::Join { .. } | Op::Apply { .. } | Op::RecursiveUnion { .. } | Op::Merge { .. } => {
                (2, Some(2))
            }
            Op::SetOp { .. } | Op::Choose { .. } | Op::WcojJoin { .. } => (2, None),
            Op::Match { .. } | Op::CreateTable { .. } => (0, Some(1)),
            _ => (1, Some(1)),
        }
    }

    /// The columns this node defines, in printed order.
    pub fn defined_cols(&self) -> Vec<ColId> {
        let mut v = Vec::new();
        match self {
            Op::Scan { cols, rowid, .. } => {
                v.extend(cols.iter().copied());
                v.extend(rowid.iter().copied());
            }
            Op::Values { cols, .. } | Op::WorkTable { cols } => v.extend(cols.iter().copied()),
            Op::Project { out } => v.extend(out.iter().filter(|o| o.expr.is_some()).map(|o| o.col)),
            Op::Apply { out, .. } => v.extend(out.iter().copied()),
            Op::Aggregate { grouping, aggs, .. } => {
                v.extend(grouping.iter().copied());
                v.extend(aggs.iter().map(|a| a.col));
            }
            Op::Window { funcs } => v.extend(funcs.iter().map(|w| w.col)),
            Op::SetOp { map, .. } | Op::RecursiveUnion { map, .. } | Op::Choose { map, .. } => {
                v.extend(map.iter().map(|m| m.target))
            }
            Op::Pivot { cells, .. } => v.extend(cells.iter().map(|c| c.agg.col)),
            Op::Unpivot { value, name, .. } => v.extend([*value, *name]),
            Op::MatchRecognize { measures, .. } => v.extend(measures.iter().map(|m| m.0)),
            Op::Match { vars, .. } => v.extend(vars.iter().map(|m| m.0)),
            Op::Expand { to, via, .. } => {
                v.push(*to);
                v.extend(via.iter().copied());
            }
            Op::PathSearch { to, path, .. } => v.extend([*to, *path]),
            Op::DocNavigate { out, .. }
            | Op::TopKByScore { out, .. }
            | Op::TimeBucket { out, .. } => v.push(*out),
            Op::Unnest {
                elem, ordinality, ..
            } => {
                v.push(*elem);
                v.extend(ordinality.iter().copied());
            }
            Op::TreeDescendants { out, depth, .. } | Op::TreeAncestors { out, depth, .. } => {
                v.push(*out);
                v.extend(depth.iter().copied());
            }
            Op::Insert { returning, .. }
            | Op::Update { returning, .. }
            | Op::Delete { returning, .. }
            | Op::Merge { returning, .. } => {
                v.extend(returning.iter().filter(|o| o.expr.is_some()).map(|o| o.col))
            }
            _ => {}
        }
        v
    }

    /// The columns this node's fields refer to without defining them, in printed order.
    pub fn used_cols(&self) -> Vec<ColId> {
        let mut v = Vec::new();
        let keys = |v: &mut Vec<ColId>, ks: &[SortKey]| v.extend(ks.iter().map(|k| k.col));
        match self {
            Op::Project { out } => v.extend(out.iter().filter(|o| o.expr.is_none()).map(|o| o.col)),
            Op::Apply { params, .. } => v.extend(params.iter().copied()),
            Op::Aggregate {
                group, sets, aggs, ..
            } => {
                v.extend(group.iter().copied());
                for s in sets.iter().flatten() {
                    v.extend(s.iter().copied());
                }
                for a in aggs {
                    keys(&mut v, &a.order);
                }
            }
            Op::Window { funcs } => {
                for w in funcs {
                    v.extend(w.partition.iter().copied());
                    keys(&mut v, &w.order);
                }
            }
            Op::Sort { keys: ks } => keys(&mut v, ks),
            Op::Distinct { on } => v.extend(on.iter().flatten().copied()),
            Op::SetOp { map, .. } | Op::Choose { map, .. } => {
                for m in map {
                    v.extend(m.sources.iter().copied());
                }
            }
            Op::RecursiveUnion { work, map, .. } => {
                v.extend(work.iter().copied());
                for m in map {
                    v.extend(m.sources.iter().copied());
                }
            }
            Op::Pivot {
                group,
                pivot,
                cells,
            } => {
                v.extend(group.iter().copied());
                v.push(*pivot);
                for c in cells {
                    keys(&mut v, &c.agg.order);
                }
            }
            Op::Unpivot { cols, .. } => v.extend(cols.iter().copied()),
            Op::MatchRecognize {
                partition, order, ..
            } => {
                v.extend(partition.iter().copied());
                keys(&mut v, order);
            }
            Op::Expand { from, .. } | Op::PathSearch { from, .. } => v.push(*from),
            Op::WcojJoin { vars, order } => {
                v.extend(vars.iter().copied());
                v.extend(order.iter().copied());
            }
            Op::DocNavigate { src, .. }
            | Op::TreeDescendants { src, .. }
            | Op::TreeAncestors { src, .. }
            | Op::TimeBucket { src, .. } => v.push(*src),
            Op::GapFill {
                bucket,
                partition,
                fill,
                ..
            } => {
                v.push(*bucket);
                v.extend(partition.iter().copied());
                v.extend(fill.iter().map(|f| f.0));
            }
            Op::Insert { map, returning, .. } => {
                v.extend(map.iter().map(|m| m.0));
                v.extend(returning.iter().filter(|o| o.expr.is_none()).map(|o| o.col));
            }
            Op::Update {
                rowid, returning, ..
            }
            | Op::Delete {
                rowid, returning, ..
            }
            | Op::Merge {
                rowid, returning, ..
            } => {
                v.push(*rowid);
                v.extend(returning.iter().filter(|o| o.expr.is_none()).map(|o| o.col));
            }
            _ => {}
        }
        v
    }

    /// The expressions this node's fields hold, in printed order.
    pub fn exprs(&self) -> Vec<ExprId> {
        let mut v = Vec::new();
        let agg = |v: &mut Vec<ExprId>, a: &AggCall| {
            v.extend(a.args.iter().copied());
            v.extend(a.filter.iter().copied());
        };
        let ret = |v: &mut Vec<ExprId>, r: &[OutItem]| v.extend(r.iter().filter_map(|o| o.expr));
        match self {
            Op::Values { rows, .. } => {
                for r in rows {
                    v.extend(r.iter().copied());
                }
            }
            Op::Filter { pred } => v.push(*pred),
            Op::Project { out } => ret(&mut v, out),
            Op::Join { on, .. } => v.extend(on.iter().copied()),
            Op::Aggregate { aggs, .. } => {
                for a in aggs {
                    agg(&mut v, a);
                }
            }
            Op::Window { funcs } => {
                for w in funcs {
                    v.extend(w.args.iter().copied());
                }
            }
            Op::Limit { count, offset, .. } => {
                v.extend(count.iter().copied());
                v.extend(offset.iter().copied());
            }
            Op::Sample { percent, seed, .. } => {
                v.push(*percent);
                v.extend(seed.iter().copied());
            }
            Op::Pivot { cells, .. } => {
                for c in cells {
                    v.push(c.value);
                    agg(&mut v, &c.agg);
                }
            }
            Op::Assert { cond, payload } => {
                v.push(*cond);
                v.extend(payload.iter().copied());
            }
            Op::Choose { when, .. } => v.extend(when.iter().copied()),
            Op::Unnest { src, .. } => v.push(*src),
            Op::TreeDescendants { max, .. } | Op::TreeAncestors { max, .. } => {
                v.extend(max.iter().copied())
            }
            Op::TopKByScore { score, k, .. } => v.extend([*score, *k]),
            Op::AsOf { at } => v.push(*at),
            Op::TimeBucket { width, origin, .. } => {
                v.push(*width);
                v.extend(origin.iter().copied());
            }
            Op::GapFill {
                from, to, width, ..
            } => v.extend([*from, *to, *width]),
            Op::Insert { returning, .. } | Op::Delete { returning, .. } => ret(&mut v, returning),
            Op::Update { set, returning, .. } => {
                v.extend(set.iter().map(|s| s.1));
                ret(&mut v, returning);
            }
            Op::Merge {
                on,
                when,
                returning,
                ..
            } => {
                v.push(*on);
                for w in when {
                    v.extend(w.cond.iter().copied());
                    match &w.action {
                        MergeAction::Update(s) | MergeAction::Insert(s) => {
                            v.extend(s.iter().map(|x| x.1))
                        }
                        MergeAction::Delete => {}
                    }
                }
                ret(&mut v, returning);
            }
            Op::Export { path, .. } => v.push(*path),
            Op::Session { value, .. } => v.extend(value.iter().copied()),
            _ => {}
        }
        v
    }
}
