//! The operators (wiki CrossDB-IR-Text-Format, "Operator catalogue"). Each node holds one [`Op`] and its input
//! node ids; the op's fields refer to columns and expressions by id.

use crate::expr::{Arg, PathStep};
use crate::graph::{GraphAction, GraphItem, LabelExpr, PathMode, PathPattern, PathPrefix};
use crate::id::{ColId, ColSet, ExprId};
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

    /// Reads a name as [`Display`](fmt::Display) prints it: parts joined by `.`, each plain or in double quotes
    /// with `""` for a quote. `None` when `text` isn't one.
    pub fn parse(text: &str) -> Option<QName> {
        let mut parts = Vec::new();
        let mut chars = text.chars().peekable();
        loop {
            let mut part = String::new();
            if chars.peek() == Some(&'"') {
                chars.next();
                loop {
                    match chars.next()? {
                        '"' if chars.peek() == Some(&'"') => {
                            chars.next();
                            part.push('"');
                        }
                        '"' => break,
                        c => part.push(c),
                    }
                }
            } else {
                while let Some(&c) = chars.peek() {
                    if c == '.' {
                        break;
                    }
                    part.push(c);
                    chars.next();
                }
                if !is_plain_ident(&part) {
                    return None;
                }
            }
            parts.push(part);
            match chars.next() {
                None => return Some(QName(parts)),
                Some('.') => {}
                Some(_) => return None,
            }
        }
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
    /// Values, then modifiers such as `json_objectagg`'s `absent_on_null` and `unique`.
    pub args: Vec<Arg>,
    pub distinct: bool,
    pub filter: Option<ExprId>,
    pub order: Vec<SortKey>,
}

/// A window function call: `#x := rank() over(partition(…) order(…) frame(…))`.
#[derive(Clone, Debug, PartialEq)]
pub struct WinCall {
    pub col: ColId,
    pub func: String,
    pub args: Vec<ExprId>,
    pub partition: Vec<ColId>,
    pub order: Vec<SortKey>,
    /// The frame clause; `None` without one (DB 41 decision 50).
    pub frame: Option<Frame>,
}

/// A window frame: `frame(rows, preceding(lit(INT64, 2)), current-row, exclude(ties))`.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub units: FrameUnits,
    pub start: FrameBound,
    /// `current-row` when CrossQL gives only a start, as ISO SQL says.
    pub end: FrameBound,
    /// `None` is `EXCLUDE NO OTHERS`, the default.
    pub exclude: Option<FrameExclude>,
}

/// One end of a frame.
#[derive(Clone, Debug, PartialEq)]
pub enum FrameBound {
    UnboundedPreceding,
    Preceding(ExprId),
    CurrentRow,
    Following(ExprId),
    UnboundedFollowing,
}

impl FrameBound {
    /// The offset expression, if any.
    pub fn offset(&self) -> Option<ExprId> {
        match self {
            FrameBound::Preceding(e) | FrameBound::Following(e) => Some(*e),
            _ => None,
        }
    }
}

/// A row pattern of `MatchRecognize` (DB 41 decision 51), kept in canonical shape: no sequence or alternation
/// holds one item or another of its own kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowPattern {
    /// A pattern variable.
    Var(String),
    /// `^`: the partition's start.
    Start,
    /// `$`: the partition's end.
    End,
    /// `()`: the empty pattern.
    Empty,
    Seq(Vec<RowPattern>),
    /// Alternatives, preferred in order.
    Alt(Vec<RowPattern>),
    /// `PERMUTE(a, b, …)`.
    Permute(Vec<RowPattern>),
    /// `{- p -}`: matched, but its rows are left out of `ALL ROWS PER MATCH`.
    Exclude(Box<RowPattern>),
    /// A quantified item: `{min, max}`, `max` `None` for no upper bound.
    Repeat {
        item: Box<RowPattern>,
        min: u32,
        max: Option<u32>,
        reluctant: bool,
    },
}

impl RowPattern {
    /// A sequence of `items`, flattened: one item is itself, none is `Empty`.
    pub fn seq(items: Vec<RowPattern>) -> RowPattern {
        let mut v = Vec::new();
        for i in items {
            match i {
                RowPattern::Seq(xs) => v.extend(xs),
                RowPattern::Empty => {}
                x => v.push(x),
            }
        }
        match v.len() {
            0 => RowPattern::Empty,
            1 => v.pop().expect("one"),
            _ => RowPattern::Seq(v),
        }
    }

    /// Alternatives, flattened: one alternative is itself.
    pub fn alt(items: Vec<RowPattern>) -> RowPattern {
        let mut v = Vec::new();
        for i in items {
            match i {
                RowPattern::Alt(xs) => v.extend(xs),
                x => v.push(x),
            }
        }
        if v.len() == 1 {
            v.pop().expect("one")
        } else {
            RowPattern::Alt(v)
        }
    }

    /// Every variable the pattern names, in first-seen order.
    pub fn vars(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.vars_into(&mut out);
        out
    }

    /// The canonical text (wiki CrossDB-IR-Text-Format, `MatchRecognize`): `a (d | f)+? $`.
    pub fn text(&self) -> String {
        let mut s = String::new();
        self.write(&mut s, 0);
        s
    }

    /// `level` 0 allows an alternation, 1 a sequence (inside a sequence), 2 only a primary (under a quantifier).
    fn write(&self, s: &mut String, level: u8) {
        let need = match self {
            RowPattern::Alt(_) => level > 0,
            RowPattern::Seq(_) => level > 1,
            RowPattern::Repeat { .. } => level > 1,
            _ => false,
        };
        if need {
            s.push('(');
            self.write(s, 0);
            s.push(')');
            return;
        }
        match self {
            RowPattern::Var(v) => write_ident(s, v),
            RowPattern::Start => s.push('^'),
            RowPattern::End => s.push('$'),
            RowPattern::Empty => s.push_str("()"),
            RowPattern::Seq(xs) => {
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        s.push(' ');
                    }
                    x.write(s, 1);
                }
            }
            RowPattern::Alt(xs) => {
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        s.push_str(" | ");
                    }
                    x.write(s, 1);
                }
            }
            RowPattern::Permute(xs) => {
                s.push_str("PERMUTE(");
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    x.write(s, 0);
                }
                s.push(')');
            }
            RowPattern::Exclude(x) => {
                s.push_str("{- ");
                x.write(s, 0);
                s.push_str(" -}");
            }
            RowPattern::Repeat {
                item,
                min,
                max,
                reluctant,
            } => {
                item.write(s, 2);
                match (*min, *max) {
                    (0, None) => s.push('*'),
                    (1, None) => s.push('+'),
                    (0, Some(1)) => s.push('?'),
                    (n, None) => s.push_str(&format!("{{{n},}}")),
                    (0, Some(m)) => s.push_str(&format!("{{,{m}}}")),
                    (n, Some(m)) if n == m => s.push_str(&format!("{{{n}}}")),
                    (n, Some(m)) => s.push_str(&format!("{{{n},{m}}}")),
                }
                if *reluctant {
                    s.push('?');
                }
            }
        }
    }

    /// Reads a row pattern: the canonical text, or CrossQL's `PATTERN` text when `crossql` (a version 1 file),
    /// where unquoted variable names fold to lowercase and `PERMUTE` is any case.
    pub fn parse(text: &str, crossql: bool) -> Result<RowPattern, String> {
        let mut p = PatternParser {
            s: text.as_bytes(),
            text,
            i: 0,
            crossql,
            depth: 0,
        };
        let r = p.alt()?;
        p.ws();
        if p.i != p.s.len() {
            return Err(format!("unexpected `{}` in the pattern", &text[p.i..]));
        }
        Ok(r)
    }

    fn vars_into(&self, out: &mut Vec<String>) {
        match self {
            RowPattern::Var(v) => {
                if !out.contains(v) {
                    out.push(v.clone());
                }
            }
            RowPattern::Seq(xs) | RowPattern::Alt(xs) | RowPattern::Permute(xs) => {
                xs.iter().for_each(|x| x.vars_into(out))
            }
            RowPattern::Exclude(x) | RowPattern::Repeat { item: x, .. } => x.vars_into(out),
            RowPattern::Start | RowPattern::End | RowPattern::Empty => {}
        }
    }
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

/// An `Unpivot` group: the input columns that fill the value columns, and the label of its rows.
#[derive(Clone, Debug, PartialEq)]
pub struct UnpivotGroup {
    pub cols: Vec<ColId>,
    pub label: ExprId,
}

/// `RecursiveUnion`'s `SEARCH` (DB 37 decision 50): `search(depth|breadth, by(#a, …), set(#s))`. The node
/// defines `set`, the `INT64` order of each row in the search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecSearch {
    pub depth_first: bool,
    pub by: Vec<ColId>,
    pub set: ColId,
}

/// `RecursiveUnion`'s `CYCLE` (DB 37 decision 50): `cycle(by(#a, …), set(#c), mark(v, d)?, using(#p))`. The node
/// defines `set`, the cycle mark (`v` on a row that closes a cycle, else `d`; `TRUE` and `FALSE` without `mark`),
/// and `using`, the path of `by` values that reached the row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecCycle {
    pub by: Vec<ColId>,
    pub set: ColId,
    pub mark: Option<(ExprId, ExprId)>,
    pub using: ColId,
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
    ApplyKind { Inner = "inner", Left = "left", Semi = "semi", Anti = "anti", Scalar = "scalar", Mark = "mark" }
);
word_enum!(
    /// `MatchRecognize`'s `rows`: one row per match, or every matched row, with or without empty matches and
    /// unmatched rows (DB 37 decision 45).
    RowsPerMatch {
        One = "one",
        All = "all",
        AllShowEmpty = "all-show-empty",
        AllOmitEmpty = "all-omit-empty",
        AllWithUnmatched = "all-with-unmatched",
    }
);
word_enum!(
    /// A frame's unit.
    FrameUnits { Rows = "rows", Range = "range", Groups = "groups" }
);
word_enum!(
    /// A frame's `EXCLUDE`, other than `NO OTHERS`.
    FrameExclude { CurrentRow = "current-row", Group = "group", Ties = "ties" }
);
word_enum!(
    /// `MatchRecognize`'s `mode`.
    PatternMode { Initial = "initial", Seek = "seek" }
);

impl RowsPerMatch {
    /// Every matched row, not one row per match.
    pub fn all(self) -> bool {
        self != RowsPerMatch::One
    }
}

word_enum!(
    /// `SetOp`'s `kind`.
    SetKind { Union = "union", Intersect = "intersect", Except = "except" }
);
word_enum!(
    /// `Sample`'s `method`.
    SampleMethod { Bernoulli = "bernoulli", System = "system" }
);
word_enum!(
    /// `Match`'s `match-mode`.
    MatchMode { RepeatableElements = "repeatable-elements", DifferentEdges = "different-edges" }
);
word_enum!(
    /// A `JsonTable` column's `wrapper`.
    Wrapper { Without = "without", Conditional = "conditional", Unconditional = "unconditional" }
);
word_enum!(
    /// A `JsonTable` column's `quotes`.
    Quotes { Keep = "keep", Omit = "omit" }
);
word_enum!(
    /// `JsonTable`'s `on-error`.
    TableOnError { Error = "error", Empty = "empty" }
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
    /// `CreateTable`'s `model`, for a table that isn't relational (DB 18, JAM-745).
    TableModel { KeyValue = "key-value", WideColumn = "wide-column" }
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

/// A `JsonTable` column's `on-empty` or `on-error`: words, and an expression after `default`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Behavior {
    Error,
    Null,
    Default(ExprId),
    EmptyArray,
    EmptyObject,
    True,
    False,
    Unknown,
}

impl Behavior {
    /// The printed word; `default` is followed by its expression.
    pub fn word(self) -> &'static str {
        match self {
            Behavior::Error => "error",
            Behavior::Null => "null",
            Behavior::Default(_) => "default",
            Behavior::EmptyArray => "empty_array",
            Behavior::EmptyObject => "empty_object",
            Behavior::True => "true",
            Behavior::False => "false",
            Behavior::Unknown => "unknown",
        }
    }

    /// The behavior a word means, other than `default`.
    pub fn from_word(w: &str) -> Option<Behavior> {
        Some(match w {
            "error" => Behavior::Error,
            "null" => Behavior::Null,
            "empty_array" => Behavior::EmptyArray,
            "empty_object" => Behavior::EmptyObject,
            "true" => Behavior::True,
            "false" => Behavior::False,
            "unknown" => Behavior::Unknown,
            _ => return None,
        })
    }
}

/// A `JsonTable` column.
#[derive(Clone, Debug, PartialEq)]
pub enum JtCol {
    /// `#a ordinality`.
    Ordinality(ColId),
    /// `#a path(e)? exists format-json wrapper(…)? quotes(…)? on-empty(…)? on-error(…)?`.
    Regular {
        col: ColId,
        path: Option<ExprId>,
        exists: bool,
        format_json: bool,
        wrapper: Option<Wrapper>,
        quotes: Option<Quotes>,
        on_empty: Option<Behavior>,
        on_error: Option<Behavior>,
    },
    /// `nested(path(e) cols(…))`.
    Nested { path: ExprId, cols: Vec<JtCol> },
}

impl JtCol {
    /// The columns defined, in printed order.
    pub fn cols(&self, out: &mut Vec<ColId>) {
        match self {
            JtCol::Ordinality(c) | JtCol::Regular { col: c, .. } => out.push(*c),
            JtCol::Nested { cols, .. } => cols.iter().for_each(|c| c.cols(out)),
        }
    }

    /// The expressions held, in printed order.
    pub fn exprs(&self, out: &mut Vec<ExprId>) {
        match self {
            JtCol::Ordinality(_) => {}
            JtCol::Regular {
                path,
                on_empty,
                on_error,
                ..
            } => {
                out.extend(*path);
                for b in [on_empty, on_error].into_iter().flatten() {
                    if let Behavior::Default(e) = b {
                        out.push(*e);
                    }
                }
            }
            JtCol::Nested { path, cols } => {
                out.push(*path);
                cols.iter().for_each(|c| c.exprs(out));
            }
        }
    }
}

/// `PathSearch`'s `select`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathSelect {
    All,
    Any,
    /// `any k`, `k` a count as in a path prefix.
    AnyK(ExprId),
    /// `shortest k`, `k` a count as in a path prefix.
    Shortest(ExprId),
    AllShortest,
}

impl PathSelect {
    /// The count it holds, if any.
    pub fn count(&self) -> Option<ExprId> {
        match self {
            PathSelect::AnyK(k) | PathSelect::Shortest(k) => Some(*k),
            _ => None,
        }
    }
}

/// A `PathSearch` hop count: a number, or a parameter (an `INT64` expression).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HopCount {
    Lit(u32),
    Expr(ExprId),
}

/// One hop of a `PathSearch` unit's `steps` (JAM-1057, decision 25az): the edge, the node reached and their
/// filters. Its columns are local to one repetition.
#[derive(Clone, Debug, PartialEq)]
pub struct Hop {
    pub label: LabelExpr,
    pub dir: Direction,
    pub to: ColId,
    pub via: Option<ColId>,
    pub edge_where: Option<ExprId>,
    pub to_labels: Option<LabelExpr>,
    pub to_where: Option<ExprId>,
}

/// What a `PathSearch` repeats: one edge, or a sequence of hops.
#[derive(Clone, Debug, PartialEq)]
pub enum RepeatUnit {
    Edge(LabelExpr, Direction),
    Steps(Vec<Hop>),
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
        /// A `mark` Apply's condition (DB 37 decision 38).
        on: Option<ExprId>,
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
        search: Option<RecSearch>,
        cycle: Option<RecCycle>,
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
    /// Each input row gives one row per group: the group's label in `name`, its columns' values in `values`
    /// (DB 37 decision 42).
    Unpivot {
        groups: Vec<UnpivotGroup>,
        values: Vec<ColId>,
        name: ColId,
        include_nulls: bool,
    },
    MatchRecognize {
        partition: Vec<ColId>,
        order: Vec<SortKey>,
        /// Each measure's column and expression (DB 41 decision 51).
        measures: Vec<(ColId, ExprId)>,
        rows: RowsPerMatch,
        skip: String,
        mode: Option<PatternMode>,
        pattern: RowPattern,
        /// `SUBSET` names and the pattern variables each stands for.
        subsets: Vec<(String, Vec<String>)>,
        /// Each pattern variable's condition, a predicate.
        define: Vec<(String, ExprId)>,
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
        pattern: Vec<PathPattern>,
        keep: Option<PathPrefix>,
        match_mode: Option<MatchMode>,
        filter: Option<ExprId>,
        optional: bool,
    },
    /// The start nodes of a graph read (CrossQL's `MATCH`).
    NodeScan {
        graph: QName,
        node: ColId,
        labels: Option<LabelExpr>,
        filter: Option<ExprId>,
        optional: bool,
    },
    Expand {
        graph: QName,
        from: ColId,
        label: LabelExpr,
        dir: Direction,
        to: ColId,
        via: Option<ColId>,
        edge_where: Option<ExprId>,
        to_labels: Option<LabelExpr>,
        to_where: Option<ExprId>,
        optional: bool,
    },
    PathSearch {
        graph: QName,
        from: ColId,
        unit: RepeatUnit,
        min_hops: HopCount,
        max_hops: Option<HopCount>,
        mode: PathMode,
        select: PathSelect,
        to: ColId,
        path: ColId,
        to_labels: Option<LabelExpr>,
        filter: Option<ExprId>,
        each_edge: Vec<(ColId, ExprId)>,
        each_node: Vec<(ColId, ExprId)>,
        optional: bool,
    },
    WcojJoin {
        vars: Vec<ColId>,
        order: Vec<ColId>,
    },
    // Documents, hierarchies, search, time series.
    DocNavigate {
        src: ColId,
        strict: bool,
        path: Vec<PathStep>,
        out: ColId,
    },
    JsonTable {
        ctx: ExprId,
        format_json: bool,
        path: ExprId,
        passing: Vec<(String, ExprId)>,
        cols: Vec<JtCol>,
        on_error: Option<TableOnError>,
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
    GraphChange {
        graph: QName,
        action: GraphAction,
        items: Vec<GraphItem>,
        detach: bool,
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
        /// `WITH (MODEL = KEY_VALUE | WIDE_COLUMN)`; `None` for a relational table.
        model: Option<TableModel>,
        /// `MAX_VERSIONS = n` on a wide-column table (DB 18 decision 263).
        max_versions: Option<u32>,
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
        if_not_exists: bool,
        include: Vec<String>,
        filter: Option<String>,
        /// `CREATE INVERTED INDEX` (DB 18): `keys` is the one document column.
        inverted: bool,
    },
    CreatePropertyGraph {
        name: QName,
        if_not_exists: bool,
        nodes: Vec<String>,
        edges: Vec<String>,
    },
    AlterPropertyGraph {
        name: QName,
        actions: Vec<String>,
    },
    CreateSchema {
        name: QName,
        if_not_exists: bool,
    },
    /// `CREATE JSON SCHEMA` (DB 18): the schema's JSON text; the catalog names it by its `$id`.
    CreateJsonSchema {
        text: String,
        if_not_exists: bool,
    },
    /// `DROP JSON SCHEMA '<$id>'` (DB 18).
    DropJsonSchema {
        id: String,
        if_exists: bool,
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
            Op::NodeScan { .. } => "NodeScan",
            Op::Expand { .. } => "Expand",
            Op::PathSearch { .. } => "PathSearch",
            Op::WcojJoin { .. } => "WcojJoin",
            Op::DocNavigate { .. } => "DocNavigate",
            Op::JsonTable { .. } => "JsonTable",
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
            Op::GraphChange { .. } => "GraphChange",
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
            Op::AlterPropertyGraph { .. } => "AlterPropertyGraph",
            Op::CreateSchema { .. } => "CreateSchema",
            Op::CreateJsonSchema { .. } => "CreateJsonSchema",
            Op::DropJsonSchema { .. } => "DropJsonSchema",
            Op::Transaction { .. } => "Transaction",
            Op::Session { .. } => "Session",
        }
    }

    /// Every operator name, in catalogue order.
    pub const NAMES: [&'static str; 55] = [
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
        "NodeScan",
        "Expand",
        "PathSearch",
        "WcojJoin",
        "DocNavigate",
        "JsonTable",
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
        "GraphChange",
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
        "AlterPropertyGraph",
        "CreateSchema",
        "CreateJsonSchema",
        "DropJsonSchema",
        "Transaction",
        "Session",
    ];

    /// The number of inputs the operator takes.
    pub fn arity(&self) -> Arity {
        match self {
            Op::Scan { .. }
            | Op::Values { .. }
            | Op::JsonTable { .. }
            | Op::WorkTable { .. }
            | Op::Truncate { .. }
            | Op::AlterTable { .. }
            | Op::DropTable { .. }
            | Op::DropIndex { .. }
            | Op::DropPropertyGraph { .. }
            | Op::DropSchema { .. }
            | Op::CreateIndex { .. }
            | Op::CreatePropertyGraph { .. }
            | Op::AlterPropertyGraph { .. }
            | Op::CreateSchema { .. }
            | Op::CreateJsonSchema { .. }
            | Op::DropJsonSchema { .. }
            | Op::Transaction { .. } => (0, Some(0)),
            Op::Join { .. } | Op::Apply { .. } | Op::RecursiveUnion { .. } | Op::Merge { .. } => {
                (2, Some(2))
            }
            Op::SetOp { .. } | Op::Choose { .. } | Op::WcojJoin { .. } => (2, None),
            Op::Match { .. }
            | Op::NodeScan { .. }
            | Op::CreateTable { .. }
            | Op::Session { .. } => (0, Some(1)),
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
            Op::SetOp { map, .. } | Op::Choose { map, .. } => {
                v.extend(map.iter().map(|m| m.target))
            }
            Op::RecursiveUnion {
                map, search, cycle, ..
            } => {
                v.extend(map.iter().map(|m| m.target));
                v.extend(search.iter().map(|s| s.set));
                if let Some(c) = cycle {
                    v.extend([c.set, c.using]);
                }
            }
            Op::Pivot { cells, .. } => v.extend(cells.iter().map(|c| c.agg.col)),
            Op::Unpivot { values, name, .. } => {
                v.extend(values.iter().copied());
                v.push(*name);
            }
            Op::MatchRecognize { measures, .. } => v.extend(measures.iter().map(|m| m.0)),
            // Every column the pattern names; the arena leaves out those the input already outputs.
            Op::Match { pattern, .. } => {
                for p in pattern {
                    v.extend(p.var);
                    p.term.cols(&mut v);
                }
                dedup(&mut v);
            }
            Op::JsonTable { cols, .. } => cols.iter().for_each(|c| c.cols(&mut v)),
            // The inserted elements; the arena leaves out those the input already outputs.
            Op::GraphChange {
                action: GraphAction::Insert,
                items,
                ..
            } => {
                items.iter().for_each(|i| i.cols(&mut v));
                dedup(&mut v);
            }
            Op::Expand { to, via, .. } => {
                v.push(*to);
                v.extend(via.iter().copied());
            }
            Op::NodeScan { node, .. } => v.push(*node),
            Op::PathSearch {
                to,
                path,
                unit,
                each_edge,
                each_node,
                ..
            } => {
                v.extend([*to, *path]);
                if let RepeatUnit::Steps(hops) = unit {
                    for h in hops {
                        v.extend(h.via.iter().copied());
                        v.push(h.to);
                    }
                }
                v.extend(each_edge.iter().map(|x| x.0));
                v.extend(each_node.iter().map(|x| x.0));
                dedup(&mut v);
            }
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

    /// The columns a `PathSearch` defines for one repetition only (its `steps` hops and its `each-edge` and
    /// `each-node` variables): defined by the node but not among its outputs (decision 25am).
    pub fn local_cols(&self) -> Vec<ColId> {
        let mut v = Vec::new();
        if let Op::PathSearch {
            unit,
            each_edge,
            each_node,
            ..
        } = self
        {
            if let RepeatUnit::Steps(hops) = unit {
                for h in hops {
                    v.extend(h.via.iter().copied());
                    v.push(h.to);
                }
            }
            v.extend(each_edge.iter().map(|x| x.0));
            v.extend(each_node.iter().map(|x| x.0));
            dedup(&mut v);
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
            Op::RecursiveUnion {
                work,
                map,
                search,
                cycle,
                ..
            } => {
                v.extend(work.iter().copied());
                for m in map {
                    v.extend(m.sources.iter().copied());
                }
                search.iter().for_each(|s| v.extend(s.by.iter().copied()));
                cycle.iter().for_each(|c| v.extend(c.by.iter().copied()));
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
            Op::Unpivot { groups, .. } => {
                groups.iter().for_each(|g| v.extend(g.cols.iter().copied()))
            }
            Op::MatchRecognize {
                partition, order, ..
            } => {
                v.extend(partition.iter().copied());
                keys(&mut v, order);
            }
            Op::Expand { from, .. } | Op::PathSearch { from, .. } => v.push(*from),
            Op::Match { .. } => v = self.defined_cols(),
            Op::GraphChange { items, .. } => items.iter().for_each(|i| i.cols(&mut v)),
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
            a.args.iter().for_each(|x| x.exprs(v));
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
            Op::RecursiveUnion {
                cycle: Some(RecCycle {
                    mark: Some((a, b)), ..
                }),
                ..
            } => v.extend([*a, *b]),
            Op::Project { out } => ret(&mut v, out),
            Op::Join { on, .. } | Op::Apply { on, .. } => v.extend(on.iter().copied()),
            Op::Aggregate { aggs, .. } => {
                for a in aggs {
                    agg(&mut v, a);
                }
            }
            Op::Window { funcs } => {
                for w in funcs {
                    v.extend(w.args.iter().copied());
                    if let Some(f) = &w.frame {
                        v.extend(f.start.offset());
                        v.extend(f.end.offset());
                    }
                }
            }
            Op::MatchRecognize {
                measures, define, ..
            } => {
                v.extend(measures.iter().map(|m| m.1));
                v.extend(define.iter().map(|d| d.1));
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
            Op::Unpivot { groups, .. } => v.extend(groups.iter().map(|g| g.label)),
            Op::Assert { cond, payload } => {
                v.push(*cond);
                v.extend(payload.iter().copied());
            }
            Op::Choose { when, .. } => v.extend(when.iter().copied()),
            Op::Unnest { src, .. } => v.push(*src),
            Op::Match {
                pattern,
                keep,
                filter,
                ..
            } => {
                for p in pattern {
                    v.extend(p.prefix.and_then(|x| x.count()));
                    p.term.exprs(&mut v);
                }
                v.extend(keep.and_then(|x| x.count()));
                v.extend(filter.iter().copied());
            }
            Op::NodeScan { filter, .. } => v.extend(filter.iter().copied()),
            Op::Expand {
                edge_where,
                to_where,
                ..
            } => v.extend(edge_where.iter().chain(to_where).copied()),
            Op::PathSearch {
                unit,
                min_hops,
                max_hops,
                select,
                filter,
                each_edge,
                each_node,
                ..
            } => {
                if let RepeatUnit::Steps(hops) = unit {
                    for h in hops {
                        v.extend(h.edge_where.iter().chain(&h.to_where).copied());
                    }
                }
                for c in std::iter::once(min_hops).chain(max_hops) {
                    if let HopCount::Expr(e) = c {
                        v.push(*e);
                    }
                }
                v.extend(select.count());
                v.extend(filter.iter().copied());
                v.extend(each_edge.iter().chain(each_node).map(|x| x.1));
            }
            Op::DocNavigate { path, .. } => path.iter().for_each(|s| s.exprs(&mut v)),
            Op::JsonTable {
                ctx,
                path,
                passing,
                cols,
                ..
            } => {
                v.extend([*ctx, *path]);
                v.extend(passing.iter().map(|p| p.1));
                cols.iter().for_each(|c| c.exprs(&mut v));
            }
            Op::GraphChange { items, .. } => items.iter().for_each(|i| i.exprs(&mut v)),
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

fn dedup(v: &mut Vec<ColId>) {
    let mut seen = ColSet::new();
    v.retain(|c| {
        let new = !seen.contains(*c);
        seen.insert(*c);
        new
    });
}

/// Most nested brackets a row pattern may hold, as the reader's other limits.
const PATTERN_DEPTH: usize = 256;

struct PatternParser<'a> {
    s: &'a [u8],
    text: &'a str,
    i: usize,
    crossql: bool,
    depth: usize,
}

impl PatternParser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        if self.s[self.i..].starts_with(t.as_bytes()) {
            self.i += t.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, t: &str) -> Result<(), String> {
        if self.eat(t) {
            Ok(())
        } else {
            Err(format!("expected `{t}` in the pattern at byte {}", self.i))
        }
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > PATTERN_DEPTH {
            return Err(format!("the pattern nests deeper than {PATTERN_DEPTH}"));
        }
        Ok(())
    }

    fn alt(&mut self) -> Result<RowPattern, String> {
        let mut v = vec![self.seq()?];
        while self.eat("|") {
            v.push(self.seq()?);
        }
        Ok(RowPattern::alt(v))
    }

    fn seq(&mut self) -> Result<RowPattern, String> {
        let mut v = Vec::new();
        while let Some(c) = self.peek() {
            if matches!(c, b'|' | b')' | b',') || self.s[self.i..].starts_with(b"-}") {
                break;
            }
            v.push(self.term()?);
        }
        Ok(RowPattern::seq(v))
    }

    fn number(&mut self) -> Result<Option<u32>, String> {
        self.ws();
        let start = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
            self.i += 1;
        }
        if start == self.i {
            return Ok(None);
        }
        self.text[start..self.i]
            .parse::<u32>()
            .map(Some)
            .map_err(|_| format!("the bound `{}` is too large", &self.text[start..self.i]))
    }

    fn term(&mut self) -> Result<RowPattern, String> {
        let item = self.primary()?;
        let (min, max) = match self.peek() {
            Some(b'*') => (0, None),
            Some(b'+') => (1, None),
            Some(b'?') => (0, Some(1)),
            Some(b'{') if !self.s[self.i..].starts_with(b"{-") => {
                self.i += 1;
                let lo = self.number()?;
                let (min, max) = if self.eat(",") {
                    (lo.unwrap_or(0), self.number()?)
                } else {
                    let n = lo.ok_or("a bound `{n}` needs its number")?;
                    (n, Some(n))
                };
                self.ws();
                if self.s.get(self.i) != Some(&b'}') {
                    return Err(format!("expected `}}` in the pattern at byte {}", self.i));
                }
                if max.is_some_and(|m| m < min) {
                    return Err(format!(
                        "the bounds {{{min},{}}} are reversed",
                        max.unwrap_or(0)
                    ));
                }
                (min, max)
            }
            _ => return Ok(item),
        };
        self.i += 1;
        let reluctant = self.s.get(self.i) == Some(&b'?');
        if reluctant {
            self.i += 1;
        }
        Ok(RowPattern::Repeat {
            item: Box::new(item),
            min,
            max,
            reluctant,
        })
    }

    fn primary(&mut self) -> Result<RowPattern, String> {
        self.enter()?;
        let r = self.primary_inner();
        self.depth -= 1;
        r
    }

    fn primary_inner(&mut self) -> Result<RowPattern, String> {
        match self.peek() {
            Some(b'^') => {
                self.i += 1;
                Ok(RowPattern::Start)
            }
            Some(b'$') => {
                self.i += 1;
                Ok(RowPattern::End)
            }
            Some(b'(') => {
                self.i += 1;
                if self.eat(")") {
                    return Ok(RowPattern::Empty);
                }
                let r = self.alt()?;
                self.expect(")")?;
                // A group keeps its own pattern; an empty group is `()`.
                Ok(r)
            }
            Some(b'{') => {
                self.expect("{-")?;
                let r = self.alt()?;
                self.expect("-}")?;
                Ok(RowPattern::Exclude(Box::new(r)))
            }
            Some(b'"') => {
                self.i += 1;
                let mut name = String::new();
                loop {
                    let rest = &self.text[self.i..];
                    let Some(c) = rest.chars().next() else {
                        return Err("an unterminated quoted name in the pattern".into());
                    };
                    self.i += c.len_utf8();
                    if c == '"' {
                        if self.s.get(self.i) == Some(&b'"') {
                            self.i += 1;
                            name.push('"');
                        } else {
                            break;
                        }
                    } else {
                        name.push(c);
                    }
                }
                if name.is_empty() {
                    return Err("an empty quoted name in the pattern".into());
                }
                Ok(RowPattern::Var(name))
            }
            Some(c) if c.is_ascii_alphabetic() || c == b'_' => {
                let start = self.i;
                while self.i < self.s.len()
                    && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_')
                {
                    self.i += 1;
                }
                let word = &self.text[start..self.i];
                let permute = if self.crossql {
                    word.eq_ignore_ascii_case("permute")
                } else {
                    word == "PERMUTE"
                };
                if permute && self.peek() == Some(b'(') {
                    self.i += 1;
                    let mut v = vec![self.alt()?];
                    while self.eat(",") {
                        v.push(self.alt()?);
                    }
                    self.expect(")")?;
                    return Ok(RowPattern::Permute(v));
                }
                Ok(RowPattern::Var(if self.crossql {
                    word.to_ascii_lowercase()
                } else {
                    word.to_owned()
                }))
            }
            Some(c) => Err(format!("unexpected `{}` in the pattern", c as char)),
            None => Err("the pattern ends early".into()),
        }
    }
}

#[cfg(test)]
mod qname_tests {
    use super::QName;

    #[test]
    fn a_printed_name_reads_back() {
        for q in [
            QName::new(&["supply"]),
            QName::new(&["main", "supply"]),
            QName::new(&["Supply", "a\"b.c"]),
        ] {
            assert_eq!(QName::parse(&q.to_string()), Some(q));
        }
        for bad in ["", "a.", "\"open", "Upper", "a..b", "\"x\"y"] {
            assert_eq!(QName::parse(bad), None, "{bad}");
        }
    }
}
