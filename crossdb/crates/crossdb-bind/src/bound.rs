//! The bound tree (user decision 8): one statement's relations and expressions in their own arena, every name
//! resolved, every expression typed with its nullability and collation, and every node with the span of the text
//! it was bound from.
//!
//! A relation ([`Rel`]) is an operator ([`RelOp`]), its input relations, its expressions, and its output columns. A
//! column reference ([`ExprKind::Column`]) names the relation that produces the column and how many query levels
//! out it is (0 for the query it is in, 1 for the query around that, as a correlated subquery's references are).

use std::sync::Arc;

use crossdb_catalog::{Ident, PropertyGraph, Table};
pub use crossdb_crossql::ast::Direction;
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use crate::collation::Coll;
use crate::functions::Overload;
use crate::types::Ty;

/// A relation's index in its [`Tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelId(pub u32);

/// An expression's index in its [`Tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExprId(pub u32);

/// What a graph value's column carries beyond its type (result model R1): the graph and the pattern's labels.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Model {
    pub graph: Option<String>,
    pub labels: Vec<String>,
    /// The element tables (indexes into the graph's vertex or edge tables) a node or edge value can come from;
    /// they type its properties in later steps. Not part of the result model.
    pub tables: Vec<usize>,
}

/// A relation's output column.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    /// The column's name, if it has one (`SELECT 1 + 1` has none).
    pub name: Option<Ident>,
    /// The range variable (table alias) that qualifies it, if any.
    pub qualifier: Option<Ident>,
    pub ty: Type,
    pub nullable: bool,
    /// For a `TEXT` column.
    pub collation: Option<Coll>,
    pub model: Model,
}

/// An expression node.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub ty: Ty,
    pub nullable: bool,
    /// For a `TEXT` expression.
    pub collation: Option<Coll>,
    pub model: Model,
    pub span: Span,
}

/// An operator applied to argument expressions. Its result type is the node's.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Not,
    Neg,
    And,
    Or,
    Xor,
    Eq,
    NotEq,
    Lt,
    Gt,
    LtEq,
    GtEq,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Concat,
    Overlaps,
    /// `IS [NOT] NULL`.
    IsNull,
    IsTrue,
    IsFalse,
    IsUnknown,
    /// `IS [NOT] JSON [kind] [WITH UNIQUE KEYS]`: the kind word (`VALUE`, `ARRAY`, `OBJECT`, `SCALAR`), and whether
    /// keys must be unique.
    IsJson {
        kind: Option<String>,
        unique: bool,
    },
    /// `IS [NOT] DISTINCT FROM`.
    IsDistinctFrom,
    /// `x IS [NOT] LABELED l`, `x : l`: the label expression as text.
    Labeled(String),
    IsDirected,
    IsTyped(Type),
    IsSourceOf,
    IsDestinationOf,
    /// `a IS ANCESTOR OF b`.
    IsAncestorOf,
    IsDescendantOf,
    /// `LEVEL OF h`.
    LevelOf,
    /// `x BETWEEN [SYMMETRIC] lo AND hi`.
    Between {
        symmetric: bool,
    },
    /// `x IN (list)`: the first argument, then the list.
    InList,
    Like,
    SimilarTo,
    LikeRegex,
    /// `d HAS path`. The arguments are the document, then the path's expressions in order.
    Has(DocPath),
    /// `d NAVIGATE path [AS type]`. The arguments are as for `Has`.
    Navigate(DocPath),
    /// `x.field`: a field of a row, record or document, or a graph element's property.
    Member(String),
    Subscript,
    AtTimeZone,
    AtLocal,
    Extract(String),
    Substring,
    /// `TRIM([side] [chars] FROM x)`: the side.
    Trim(Option<String>),
    Overlay,
    CurrentDatetime(String),
    Row,
    Array,
    List,
    Record(Vec<String>),
    Path,
    /// `CASE`: `[operand,] (when, then)*, [else]`.
    Case {
        operand: bool,
        else_: bool,
    },
    /// A SQL/JSON function, by name, and its options. The arguments are: for `JSON_VALUE`, `JSON_QUERY` and
    /// `JSON_EXISTS`, the context, the path, the `PASSING` values, then the `DEFAULT` expressions of `on_empty` and
    /// `on_error`; for `JSON_OBJECT` and `JSON_OBJECTAGG`, keys and values in turn; for `JSON_ARRAYAGG`, the value,
    /// then the `ORDER BY` keys; otherwise the values.
    Json {
        name: &'static str,
        detail: Box<JsonDetail>,
    },
    /// A typed literal (`DATE '...'`): its type word and its string literal's source text, if written.
    Typed {
        word: String,
        value: Option<String>,
    },
    /// `INTERVAL '...' qualifier`: the string literal's source text and the qualifier as written
    /// (`DAY(2) TO SECOND(3)`).
    Interval {
        value: String,
        qualifier: String,
    },
    /// `DEFAULT` in an `INSERT` or `UPDATE`.
    Default,
}

/// A SQL/JSON `ON EMPTY` or `ON ERROR` behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonOn {
    Error,
    Null,
    Default(ExprId),
    EmptyArray,
    EmptyObject,
    True,
    False,
    Unknown,
}

/// A SQL/JSON function's options (DB 37 decision 26).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JsonDetail {
    /// The arguments written with `FORMAT JSON`.
    pub format_json: Vec<ExprId>,
    /// The `PASSING` names, one per `PASSING` value.
    pub passing: Vec<String>,
    pub on_empty: Option<JsonOn>,
    pub on_error: Option<JsonOn>,
    /// `WITHOUT`, `CONDITIONAL` or `UNCONDITIONAL` (`WITH` alone) `WRAPPER`.
    pub wrapper: Option<String>,
    /// `KEEP QUOTES` (true) or `OMIT QUOTES`.
    pub keep_quotes: Option<bool>,
    /// `NULL ON NULL` (true) or `ABSENT ON NULL`.
    pub null_on_null: Option<bool>,
    /// `WITH UNIQUE KEYS` (true) or `WITHOUT UNIQUE KEYS`.
    pub unique_keys: Option<bool>,
    /// `JSON_ARRAYAGG`'s `ORDER BY`.
    pub order_by: Vec<SortKey>,
}

/// A GQL data-change statement's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphAction {
    Insert,
    Set,
    Remove,
    Delete,
}

impl GraphAction {
    /// The statement's keyword.
    pub fn word(self) -> &'static str {
        match self {
            GraphAction::Insert => "INSERT",
            GraphAction::Set => "SET",
            GraphAction::Remove => "REMOVE",
            GraphAction::Delete => "DELETE",
        }
    }
}

/// One inserted element (DB 37 decision 26). A variable already bound refers to that element; a new one
/// names the inserted element.
#[derive(Debug, Clone, PartialEq)]
pub struct InsertElement {
    pub variable: Option<Ident>,
    /// `None` for a node; `Right`, `Left` or `Undirected` for an edge.
    pub direction: Option<EdgeDirection>,
    pub labels: Vec<Ident>,
    pub properties: Vec<(Ident, ExprId)>,
}

/// One item of a GQL data change (DB 37 decision 26). `var` is the element variable as an expression.
#[derive(Debug, Clone, PartialEq)]
pub enum GraphItem {
    /// A node, then edge and node in turn.
    InsertPath(Vec<InsertElement>),
    SetProperty {
        var: ExprId,
        property: Ident,
        value: ExprId,
    },
    SetAll {
        var: ExprId,
        properties: Vec<(Ident, ExprId)>,
    },
    SetLabel {
        var: ExprId,
        label: Ident,
    },
    RemoveProperty {
        var: ExprId,
        property: Ident,
    },
    RemoveLabel {
        var: ExprId,
        label: Ident,
    },
    Delete(ExprId),
}

/// One `SET` clause (DB 37 decision 26): `columns` has one entry, with `path` naming the document
/// members below it, or, for a row assignment `(a, b) = v`, several entries and an empty path.
#[derive(Debug, Clone, PartialEq)]
pub struct SetItem {
    pub columns: Vec<usize>,
    pub path: Vec<String>,
    pub value: ExprId,
}

/// One `MERGE` `WHEN` clause (DB 37 decision 26).
#[derive(Debug, Clone, PartialEq)]
pub struct MergeWhen {
    pub matched: bool,
    pub cond: Option<ExprId>,
    pub action: MergeAction,
}

/// What a `MERGE` clause does.
#[derive(Debug, Clone, PartialEq)]
pub enum MergeAction {
    Update(Vec<SetItem>),
    Delete,
    /// The target columns, and the values (`None` for `DEFAULT VALUES`).
    Insert {
        columns: Vec<usize>,
        values: Option<Vec<ExprId>>,
    },
}

/// `JSON_TABLE`'s structure (DB 37 decision 26).
#[derive(Debug, Clone, PartialEq)]
pub struct JsonTableDetail {
    pub context: ExprId,
    /// The context was written with `FORMAT JSON`.
    pub format_json: bool,
    /// The row path: a text literal or a parameter.
    pub path: ExprId,
    /// The `PASSING` names and values.
    pub passing: Vec<(String, ExprId)>,
    pub columns: Vec<JsonTableColumn>,
    /// `ERROR ON ERROR` (true) or `EMPTY [ARRAY] ON ERROR`.
    pub error_on_error: Option<bool>,
}

/// A `JSON_TABLE` column.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonTableColumn {
    /// `FOR ORDINALITY`.
    Ordinality,
    Regular {
        path: Option<ExprId>,
        exists: bool,
        format_json: bool,
        wrapper: Option<String>,
        keep_quotes: Option<bool>,
        on_empty: Option<JsonOn>,
        on_error: Option<JsonOn>,
    },
    /// `NESTED PATH p COLUMNS (...)`.
    Nested {
        path: ExprId,
        columns: Vec<JsonTableColumn>,
    },
}

/// A document path (DB 37 decision 26): `LAX` or `STRICT`, and its steps.
#[derive(Debug, Clone, PartialEq)]
pub struct DocPath {
    pub strict: bool,
    pub steps: Vec<DocStep>,
}

/// One step of a document path.
#[derive(Debug, Clone, PartialEq)]
pub enum DocStep {
    /// `.name`.
    Member(String),
    /// `.*`.
    Wildcard,
    /// `[*]` (`indexes` is `None`) or `[i, j TO k]`, with an optional `WHERE` filter over `@`.
    Elements {
        indexes: Option<Vec<(ExprId, Option<ExprId>)>>,
        filter: Option<ExprId>,
    },
}

/// How a subquery is used.
#[derive(Debug, Clone, PartialEq)]
pub enum SubqueryKind {
    Scalar,
    Exists,
    /// `x IN (query)`.
    In,
    /// `x op ALL|ANY (query)`: the comparison and the quantifier.
    Quantified(Box<Op>, String),
    /// `ARRAY(query)`.
    Array,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    /// A literal: its source text.
    Literal(String),
    /// A parameter, by its index in [`Statement::params`].
    Param(usize),
    /// A column of relation `rel`, `levels` queries out.
    Column {
        levels: u32,
        rel: RelId,
        index: usize,
    },
    /// `@` in a NAVIGATE filter.
    Current,
    /// A local column of a [`RelOp::PathSearch`]: one repetition's edge or node (decision 25am).
    Local {
        rel: RelId,
        index: usize,
    },
    /// A MATCH_RECOGNIZE input column qualified by a pattern variable or subset (`d.qty`): the column at the last
    /// row mapped to `var` (DB 41 decision 51). `var` is folded to lowercase unless it was quoted.
    PatternColumn {
        var: String,
        rel: RelId,
        index: usize,
    },
    Op {
        op: Op,
        args: Vec<ExprId>,
        negated: bool,
    },
    /// A built-in function call.
    Call {
        function: &'static Overload,
        args: Vec<ExprId>,
        distinct: bool,
        filter: Option<ExprId>,
        order_by: Vec<SortKey>,
        within: Option<SortKey>,
        over: Option<Window>,
    },
    /// A conversion, written (`CAST`) or implicit.
    Cast { expr: ExprId, implicit: bool },
    /// `COLLATE name`.
    Collate(ExprId),
    Subquery {
        kind: SubqueryKind,
        rel: RelId,
        operand: Option<ExprId>,
    },
}

/// One `ORDER BY` key.
#[derive(Debug, Clone, PartialEq)]
pub struct SortKey {
    pub expr: ExprId,
    pub ascending: bool,
    pub nulls_first: Option<bool>,
}

/// A window: partitions, order and frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub partition_by: Vec<ExprId>,
    pub order_by: Vec<SortKey>,
    pub frame: Option<Frame>,
}

/// A window frame (DB 41 decision 50). A frame written with one bound ends at `CURRENT ROW`.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub units: FrameUnits,
    pub start: FrameBound,
    pub end: FrameBound,
    /// `None` is `EXCLUDE NO OTHERS`.
    pub exclude: Option<FrameExclude>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameUnits {
    Rows,
    Range,
    Groups,
}

/// One end of a frame; an offset is `INT64` for `ROWS` and `GROUPS`, and the ORDER BY key's type (or `INTERVAL`)
/// for `RANGE`.
#[derive(Debug, Clone, PartialEq)]
pub enum FrameBound {
    UnboundedPreceding,
    Preceding(ExprId),
    CurrentRow,
    Following(ExprId),
    UnboundedFollowing,
}

impl FrameBound {
    /// The bound's place in a frame: an end may not come before its start.
    pub fn rank(&self) -> u8 {
        match self {
            FrameBound::UnboundedPreceding => 0,
            FrameBound::Preceding(_) => 1,
            FrameBound::CurrentRow => 2,
            FrameBound::Following(_) => 3,
            FrameBound::UnboundedFollowing => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameExclude {
    CurrentRow,
    Group,
    Ties,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
    Cross,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetKind {
    Union,
    Except,
    Intersect,
}

/// A label expression (DB 37 decision 30).
#[derive(Debug, Clone, PartialEq)]
pub enum LabelTree {
    Name(Ident),
    /// `ANY LABEL`.
    Wildcard,
    Not(Box<LabelTree>),
    And(Vec<LabelTree>),
    Or(Vec<LabelTree>),
}

/// A node test: its labels (`IS ...`), the node tables they allow (indexes into the graph's vertex tables) and
/// its `WHERE`.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeTest {
    pub labels: Option<LabelTree>,
    pub tables: Vec<usize>,
    pub filter: Option<ExprId>,
}

/// An edge test: its label expression, direction and the edge tables they allow.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeTest {
    pub labels: LabelTree,
    pub direction: Direction,
    pub tables: Vec<usize>,
}

/// One hop of a `REACH` repeat unit: its edge, the node reached and their filters. `via` and `to` are local
/// columns of the [`RelOp::PathSearch`] (decision 25am).
#[derive(Debug, Clone, PartialEq)]
pub struct HopStep {
    pub edge: EdgeTest,
    pub via: Option<usize>,
    pub edge_where: Option<ExprId>,
    pub to: usize,
    pub to_node: NodeTest,
}

/// What `REACH` repeats.
#[derive(Debug, Clone, PartialEq)]
pub enum Repeat {
    Edge(EdgeTest),
    Hops(Vec<HopStep>),
}

/// A hop count: a number, or an `INT64` parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    Lit(u32),
    Param(ExprId),
}

/// `REACH`'s path selection. A count is an `INT64` literal or parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathSelect {
    All,
    Any,
    AnyK(ExprId),
    Shortest(ExprId),
    AllShortest,
}

/// `REACH`'s repetition rule: `REPEATS ALLOWED` (walk), `NO REPEATED EDGES` (trail) or `NO REPEATED NODES`
/// (acyclic).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathMode {
    Walk,
    Trail,
    Acyclic,
}

/// A relation operator and what it carries. Inputs and expressions are on the [`Rel`].
#[derive(Debug, Clone, PartialEq)]
pub enum RelOp {
    /// A table scan.
    Table(Arc<Table>),
    /// One row with no columns: `SELECT` with no `FROM`.
    OneRow,
    /// `VALUES`: the expressions row by row.
    Values {
        rows: usize,
    },
    /// Keeps the rows whose first expression is true.
    Filter,
    /// The expressions are the output columns.
    Project {
        distinct: bool,
    },
    /// The input's columns, then the expressions (`EXTEND`, window functions).
    Extend,
    /// `[LATERAL] left JOIN right [ON expr]`.
    Join {
        kind: JoinKind,
        lateral: bool,
    },
    /// The first `keys` expressions are the grouping keys, the rest the aggregates; `sets` are the grouping sets as
    /// lists of key positions (one set of every key for a plain `GROUP BY`).
    Aggregate {
        keys: usize,
        sets: Vec<Vec<usize>>,
    },
    Sort(Vec<(bool, Option<bool>)>),
    /// `LIMIT` / `OFFSET` / `FETCH`: which of limit and offset the expressions hold, in that order.
    Limit {
        limit: bool,
        offset: bool,
        with_ties: bool,
    },
    /// `pairs` gives each output column's position in the left and the right input; `None` where a `BY NAME`
    /// union has no such column on that side.
    SetOp {
        kind: SetKind,
        all: bool,
        by_name: bool,
        outer: Option<String>,
        pairs: Vec<(Option<usize>, Option<usize>)>,
    },
    /// A common table expression's body, named. `SEARCH` and `CYCLE` add their columns after the body's.
    Cte {
        name: Ident,
        recursive: bool,
        search: Option<CteSearch>,
        cycle: Option<CteCycle>,
    },
    /// A reference to a common table expression (its [`RelOp::Cte`] relation is the first input).
    CteRef,
    /// `UNNEST`: one column per expression, plus the ordinality.
    Unnest {
        ordinality: bool,
        outer: bool,
    },
    /// `JSON_TABLE`. The expressions are the context, the `PASSING` values, then the paths and `DEFAULT`
    /// expressions the detail names. The output columns are the detail's ordinality and regular columns, in order.
    JsonTable(Box<JsonTableDetail>),
    /// `MATCH NODE n ...`: one row per input row and node that passes the test; the output is the input's columns,
    /// then the node. With no input, the nodes alone. `optional` keeps an input row with no node, the node null.
    NodeScan {
        graph: Arc<PropertyGraph>,
        node: NodeTest,
        optional: bool,
    },
    /// `FOLLOW dir labels [AS e] TO m ...`: from the input's node column `from`, one row per edge and node reached.
    /// The output is the input's columns, then the edge if `via`, then the node unless `to` names an input column
    /// (a hop back to a node already bound, which then only filters).
    Expand {
        graph: Arc<PropertyGraph>,
        from: usize,
        edge: EdgeTest,
        via: bool,
        edge_where: Option<ExprId>,
        to: Option<usize>,
        to_node: NodeTest,
        optional: bool,
    },
    /// `REACH ...` from the input's node column `from`: the output is the input's columns, the node reached and
    /// the path. `locals` are the columns that live only inside one repetition (decision 25am); expressions
    /// reach them with [`ExprKind::Local`].
    PathSearch {
        graph: Arc<PropertyGraph>,
        from: usize,
        unit: Repeat,
        min: Count,
        max: Option<Count>,
        mode: PathMode,
        select: PathSelect,
        to_node: NodeTest,
        each_edge: Vec<(usize, ExprId)>,
        each_node: Vec<(usize, ExprId)>,
        locals: Vec<Column>,
        optional: bool,
    },
    /// `ANCESTORS OF` / `DESCENDANTS OF`.
    Hierarchy {
        ancestors: bool,
        inclusive: bool,
        depth: bool,
    },
    /// `PIVOT`. The expressions are the `aggs` aggregate expressions, the `FOR` expression, then the values;
    /// `group` lists the input columns that pass through, in order.
    Pivot {
        aggs: usize,
        group: Vec<usize>,
    },
    /// `UNPIVOT`: `kept` lists the input columns that pass through, in order; each group's input columns fill the
    /// value columns, and its label goes in the name column.
    Unpivot {
        include_nulls: bool,
        kept: Vec<usize>,
        groups: Vec<UnpivotGroup>,
    },
    /// `MATCH_RECOGNIZE`. The expressions are the `PARTITION BY` keys, the `ORDER BY` keys, the `DEFINE`
    /// conditions, then the `MEASURES`, as the detail counts them.
    MatchRecognize(Box<MatchRecognizeDetail>),
    Sample {
        method: String,
    },
    /// `ASSERT`: the conditions and an optional message.
    Assert,
    Describe,
    /// `TEE` or `FORK`: each input is a branch.
    Tee,
    Fork,
    /// `IF`: each input is a branch; the expressions are the conditions.
    If,
    /// The statement ends here with no result (`FINISH`).
    Finish,
    /// Data change on a table: the input is the new rows (`INSERT`) or the rows to change. Each change outputs
    /// the table's columns for the rows it changed: the new values, and the old ones for `DELETE` (decision 25s).
    Insert {
        table: Arc<Table>,
        columns: Vec<usize>,
    },
    /// The `SET` clauses, in order; their values are also the node's expressions.
    Update {
        table: Arc<Table>,
        set: Vec<SetItem>,
    },
    Delete {
        table: Arc<Table>,
    },
    /// `TRUNCATE`: every row of the table goes (DB 37 decision 54).
    Truncate {
        table: Arc<Table>,
    },
    /// `UPSERT INTO t [ON KEY (...)]` (decisions 25r, 25u, 25v): `columns` gives each input column's table
    /// column, and `key` the key's columns. A row whose key matches overwrites every non-key input column; any
    /// other row is inserted.
    Upsert {
        table: Arc<Table>,
        columns: Vec<usize>,
        key: Vec<usize>,
    },
    /// The input is the full join of target and source on `on`; the `WHEN` clauses are in order.
    Merge {
        table: Arc<Table>,
        on: ExprId,
        whens: Vec<MergeWhen>,
    },
    /// Graph data change (GQL `INSERT`, `SET`, `REMOVE`, `DELETE`). Every item's expressions are also the
    /// node's expressions.
    GraphChange {
        graph: Arc<PropertyGraph>,
        action: GraphAction,
        items: Vec<GraphItem>,
        /// `DETACH DELETE` (true) or `NODETACH DELETE` (false); `None` otherwise.
        detach: Option<bool>,
    },
    /// The pipe's `CREATE TABLE`: the input's rows go into the new table.
    CreateTableAs {
        name: Ident,
    },
    /// A GQL `LET` or `FOR`: extends its input.
    Let,
}

impl RelOp {
    /// A step that changes stored rows. It outputs the rows it changed (decision 25s).
    pub fn is_change(&self) -> bool {
        matches!(
            self,
            RelOp::Insert { .. }
                | RelOp::Update { .. }
                | RelOp::Delete { .. }
                | RelOp::Upsert { .. }
                | RelOp::Merge { .. }
                | RelOp::Truncate { .. }
                | RelOp::GraphChange { .. }
        )
    }
}

/// `SEARCH DEPTH|BREADTH FIRST BY ... SET s` of `WITH RECURSIVE`: the order and the positions of its `BY` columns.
#[derive(Debug, Clone, PartialEq)]
pub struct CteSearch {
    pub depth_first: bool,
    pub by: Vec<usize>,
}

/// `CYCLE ... SET c [TO v DEFAULT d] USING p` of `WITH RECURSIVE`: the positions of its columns, and its `TO` and
/// `DEFAULT` values, of the cycle column's type.
#[derive(Debug, Clone, PartialEq)]
pub struct CteCycle {
    pub by: Vec<usize>,
    pub mark: Option<(ExprId, ExprId)>,
}

/// An `UNPIVOT` group: its input columns, and its label's text, decoded (DB 37 decision 44 for the default).
#[derive(Debug, Clone, PartialEq)]
pub struct UnpivotGroup {
    pub columns: Vec<usize>,
    pub label: String,
}

/// What lowering needs of a `MATCH_RECOGNIZE` besides its expressions: the IR keeps the measures, the pattern and
/// the conditions as their CrossQL text (wiki CrossDB-IR-Text-Format, `MatchRecognize`).
#[derive(Debug, Clone, PartialEq)]
pub struct MatchRecognizeDetail {
    pub partition: usize,
    /// Each `ORDER BY` key's (ascending, nulls first).
    pub order: Vec<(bool, Option<bool>)>,
    /// Each measure's text, in order.
    pub measures: Vec<String>,
    pub rows: RowsPerMatch,
    /// `AFTER MATCH SKIP`'s words, `PAST LAST ROW` when absent.
    pub skip: String,
    /// `INITIAL` (false) or `SEEK` (true).
    pub seek: Option<bool>,
    pub pattern: String,
    pub subsets: Vec<(String, Vec<String>)>,
    /// Each pattern variable's name and condition text.
    pub define: Vec<(String, String)>,
}

/// `ROWS PER MATCH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowsPerMatch {
    One,
    All,
    AllShowEmpty,
    AllOmitEmpty,
    AllWithUnmatched,
}

/// A relation node.
#[derive(Debug, Clone, PartialEq)]
pub struct Rel {
    pub op: RelOp,
    pub inputs: Vec<RelId>,
    pub exprs: Vec<ExprId>,
    pub columns: Vec<Column>,
    pub span: Span,
}

/// A statement's arena.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tree {
    pub rels: Vec<Rel>,
    pub exprs: Vec<Expr>,
}

impl Tree {
    pub fn push_rel(&mut self, r: Rel) -> RelId {
        self.rels.push(r);
        RelId(u32::try_from(self.rels.len() - 1).expect("fewer than 2^32 relations"))
    }

    pub fn push_expr(&mut self, e: Expr) -> ExprId {
        self.exprs.push(e);
        ExprId(u32::try_from(self.exprs.len() - 1).expect("fewer than 2^32 expressions"))
    }

    pub fn rel(&self, id: RelId) -> &Rel {
        &self.rels[id.0 as usize]
    }

    pub fn rel_mut(&mut self, id: RelId) -> &mut Rel {
        &mut self.rels[id.0 as usize]
    }

    pub fn expr(&self, id: ExprId) -> &Expr {
        &self.exprs[id.0 as usize]
    }

    pub fn expr_mut(&mut self, id: ExprId) -> &mut Expr {
        &mut self.exprs[id.0 as usize]
    }
}

/// A parameter and its type.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// `$name`, `$1`, or `?` with its position (`?1`, `?2`, ...).
    pub name: String,
    pub ty: Ty,
    /// The first place it is used.
    pub span: Span,
}

/// A privilege a statement needs (user decision 12): the object, the privilege and the columns it touches.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Privilege {
    pub object: ObjectRef,
    pub action: Action,
    /// The columns, for a column privilege; empty for the whole object.
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ObjectRef {
    Table(String),
    Graph(String),
    Index(String),
    Schema(String),
}

/// The SQL privileges (ISO/IEC 9075-2, "privileges"), and the DDL actions DB 103 grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Action {
    Select,
    Insert,
    Update,
    Delete,
    Truncate,
    References,
    Create,
    Alter,
    Drop,
}

/// What a schema statement does, ready for a catalog to apply (`crate::apply`). Each also keeps its clauses as the
/// canonical CrossQL printer writes them (`crossdb_crossql::print::clause`), which its IR operator holds (DB 37
/// decision 55).
#[derive(Debug, Clone, PartialEq)]
pub enum Ddl {
    CreateTable {
        table: Table,
        or_replace: bool,
        if_not_exists: bool,
        /// The column definitions as written, in order.
        columns: Vec<String>,
        /// The table constraints as written, in order.
        constraints: Vec<String>,
    },
    AlterTable {
        from: crossdb_catalog::Name,
        table: Table,
        /// The actions as written, in order.
        actions: Vec<String>,
    },
    DropTable {
        name: crossdb_catalog::Name,
        if_exists: bool,
        /// `CASCADE` (true) or `RESTRICT`, the default.
        cascade: bool,
    },
    CreateIndex {
        index: crossdb_catalog::Index,
        if_not_exists: bool,
        /// The key columns as written, each with its direction if given.
        keys: Vec<String>,
    },
    DropIndex {
        name: crossdb_catalog::Name,
        if_exists: bool,
    },
    CreateGraph {
        graph: PropertyGraph,
        if_not_exists: bool,
        /// The vertex tables, then the edge tables, as written.
        nodes: Vec<String>,
        edges: Vec<String>,
    },
    AlterGraph {
        graph: PropertyGraph,
        /// The action as written.
        actions: Vec<String>,
    },
    DropGraph {
        name: crossdb_catalog::Name,
        if_exists: bool,
        cascade: bool,
    },
    /// `CREATE SCHEMA`: schemas come with DB 25, so nothing to apply yet.
    CreateSchema {
        name: crossdb_catalog::Name,
        if_not_exists: bool,
    },
    /// `DROP SCHEMA`: nothing to apply yet.
    DropSchema {
        name: crossdb_catalog::Name,
        if_exists: bool,
        cascade: bool,
    },
}

/// A transaction statement's action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnAction {
    Start,
    Commit,
    Rollback,
    Savepoint,
    Release,
    Set,
}

/// A transaction control statement (DB 37 decision 26): what it does and its modes.
#[derive(Debug, Clone, PartialEq)]
pub struct Transaction {
    pub action: TxnAction,
    /// The savepoint, for `SAVEPOINT`, `RELEASE SAVEPOINT` and `ROLLBACK TO SAVEPOINT`.
    pub name: Option<Ident>,
    /// The isolation level as CrossQL writes it: `READ COMMITTED`, `SERIALIZABLE`, ...
    pub isolation: Option<String>,
    /// `READ ONLY` (true) or `READ WRITE` (false).
    pub read_only: Option<bool>,
    /// `AND CHAIN`.
    pub chain: bool,
}

/// A session statement's action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionAction {
    Set,
    Reset,
    Close,
}

/// One session command (DB 37 decision 26). A GQL session statement can hold several.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionItem {
    pub action: SessionAction,
    /// What is set or reset, in CrossQL's words: `GRAPH supply`, `TIME ZONE '+01:00'`, `VALUE $p`, ...
    pub item: Option<String>,
    /// The value a `SESSION SET VALUE` assigns.
    pub value: Option<ExprId>,
    /// The query a `SESSION SET TABLE` assigns.
    pub table: Option<RelId>,
}

/// What kind of statement it is.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// A query: its result relations (more than one with `TEE` or `FORK`).
    Query,
    /// Data change.
    Change,
    Ddl(Box<Ddl>),
    /// Transaction control.
    Transaction(Transaction),
    /// Session settings, one item per command.
    Session(Vec<SessionItem>),
}

impl Kind {
    /// A DDL statement's kind.
    pub fn ddl(d: Ddl) -> Kind {
        Kind::Ddl(Box::new(d))
    }
}

/// A bound statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    pub kind: Kind,
    pub tree: Tree,
    /// The relation whose rows the statement returns (or changes), if any.
    pub root: Option<RelId>,
    /// The result relations, in order: one for a plain query, several with `TEE` or `FORK`.
    pub results: Vec<RelId>,
    pub params: Vec<Param>,
    /// The privileges the statement needs, sorted, each once.
    pub privileges: Vec<Privilege>,
    pub span: Span,
    /// Set for `EXPLAIN statement` (DB 46): the rest of the statement is the one explained.
    pub explain: Option<Explain>,
}

/// `EXPLAIN [ANALYZE]` before a statement (DB 46 decision 18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Explain {
    /// `EXPLAIN ANALYZE`: the statement runs and the plan's rows carry `actual_rows` (DB 46b).
    pub analyze: bool,
    /// The span of `EXPLAIN [ANALYZE]`.
    pub span: Span,
}

impl Statement {
    /// The result relations' columns, in order.
    pub fn result_columns(&self) -> Vec<&[Column]> {
        self.results
            .iter()
            .map(|r| self.tree.rel(*r).columns.as_slice())
            .collect()
    }
}
