//! The typed AST of CrossQL 1.
//!
//! Each statement has its own arena, [`Ast`]. Nodes refer to each other by [`Id`], a typed `u32` index into it, and
//! every node has a [`Span`] (`ast.span(id)`). The node types follow the grammar's rules (`grammar/crossql-1.ebnf`;
//! wiki: CrossDB-CrossQL-Reference, "Grammar"), named after them where one rule makes one node. Comments and
//! whitespace are not kept. The grammar accepts a superset of CrossQL in a few places (wiki: "Binder rules"); the AST
//! keeps what was written and the binder (DB 36) rejects what it must.
//!
//! Small closed choices of option words (a frame unit, a referential action) are kept as the [`Kw`] that was written,
//! and each field's documentation names the words the grammar allows there.

use std::fmt;
use std::marker::PhantomData;
use std::ops::Index;

use crate::keywords::Kw;
use crate::span::Span;

/// A typed index of a node in an [`Ast`].
pub struct Id<T> {
    raw: u32,
    _t: PhantomData<fn() -> T>,
}

impl<T> Id<T> {
    pub fn index(self) -> usize {
        self.raw as usize
    }
}

impl<T> Clone for Id<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Id<T> {}
impl<T> PartialEq for Id<T> {
    fn eq(&self, o: &Self) -> bool {
        self.raw == o.raw
    }
}
impl<T> Eq for Id<T> {}
impl<T> fmt::Debug for Id<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.raw)
    }
}

/// A node type stored in the arena.
pub trait NodeKind: Sized {
    fn wrap(self) -> Node;
    fn get(n: &Node) -> Option<&Self>;
}

macro_rules! nodes {
    ($($t:ident),* $(,)?) => {
        /// Any node.
        #[derive(Debug, Clone, PartialEq)]
        pub enum Node { $($t($t)),* }
        $(impl NodeKind for $t {
            fn wrap(self) -> Node { Node::$t(self) }
            fn get(n: &Node) -> Option<&Self> { match n { Node::$t(x) => Some(x), _ => None } }
        })*
    };
}

nodes!(
    Statement,
    Query,
    TableRef,
    Expr,
    PipeStep,
    LabelExpr,
    Type,
    GraphTable,
    CreateTable,
    ColumnDefinition,
    TableConstraint,
);

/// One statement's nodes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ast {
    nodes: Vec<Node>,
    spans: Vec<Span>,
    /// The delimited names and parameters whose escapes name no Unicode scalar value (DB 37 decision 40): the
    /// binder refuses them (`CQ-SYN-0009`).
    bad_escapes: Vec<Span>,
}

impl Ast {
    pub fn new() -> Ast {
        Ast::default()
    }

    pub fn push<T: NodeKind>(&mut self, node: T, span: Span) -> Id<T> {
        let raw = u32::try_from(self.nodes.len()).expect("fewer than 2^32 nodes");
        self.nodes.push(node.wrap());
        self.spans.push(span);
        Id {
            raw,
            _t: PhantomData,
        }
    }

    /// Notes a name token whose escapes can't be decoded.
    pub fn note_bad_escape(&mut self, span: Span) {
        self.bad_escapes.push(span);
    }

    /// The name tokens whose escapes can't be decoded, in source order.
    pub fn bad_escapes(&self) -> &[Span] {
        &self.bad_escapes
    }

    pub fn span<T>(&self, id: Id<T>) -> Span {
        self.spans[id.index()]
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Each node's span, in the order of [`Ast::nodes`].
    pub fn spans(&self) -> &[Span] {
        &self.spans
    }
}

impl<T: NodeKind> Index<Id<T>> for Ast {
    type Output = T;
    fn index(&self, id: Id<T>) -> &T {
        T::get(&self.nodes[id.index()]).expect("an Id indexes a node of its own type")
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Names and literals

/// `Identifier`: a regular identifier, a non-reserved word, or a delimited identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub span: Span,
    /// The name: the text as written for a regular identifier; the text between the quotes, with escapes resolved,
    /// for a delimited one.
    pub value: Box<str>,
    /// Delimited (quoted): compared exactly. Regular names are compared with default case folding (DB 24).
    pub quoted: bool,
}

/// `Name`: identifiers separated by `.`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    pub span: Span,
    pub parts: Vec<Ident>,
}

/// The kinds of `Literal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiteralKind {
    /// `StringLiteral`: one `'...'`.
    String,
    Unicode,
    Binary,
    Exact,
    Approximate,
    True,
    False,
    Unknown,
    Null,
}

/// A literal: its kind and its token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Literal {
    pub kind: LiteralKind,
    pub span: Span,
}

/// A parameter marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Param {
    /// `$name` or `$1`: its text after `$`.
    Named(Box<str>),
    /// `?`.
    Positional,
}

// ---------------------------------------------------------------------------------------------------------------
// Statements

/// A statement.
#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    Query(Id<Query>),
    /// `ADD NODE ... [|> step ...]`: a graph write with no input.
    AddNode {
        node: AddNode,
        pipes: Vec<Id<PipeStep>>,
    },
    Truncate(Name),
    CreateTable(Id<CreateTable>),
    CreateIndex(CreateIndex),
    CreatePropertyGraph(CreatePropertyGraph),
    CreateSchema {
        if_not_exists: bool,
        name: Name,
    },
    /// `CREATE JSON SCHEMA [IF NOT EXISTS] 'text'` (DB 18, JAM-745): the schema is named by its own `$id`.
    CreateJsonSchema {
        if_not_exists: bool,
        /// One `CHARACTER_STRING`: the schema's JSON text.
        text: Literal,
    },
    AlterTable {
        name: Name,
        actions: Vec<AlterTableAction>,
    },
    AlterPropertyGraph {
        name: Name,
        action: AlterGraphAction,
    },
    Drop(Drop),
    StartTransaction(Vec<TransactionMode>),
    Commit {
        chain: Option<bool>,
    },
    Rollback {
        chain: Option<bool>,
        to_savepoint: Option<Ident>,
    },
    Savepoint(Ident),
    Release(Ident),
    SetSessionCharacteristics(Vec<TransactionMode>),
    /// `SET SESSION SCAN POLICY FORBID | ALLOW` (DB 46, JAM-773).
    SetSessionScanPolicy {
        forbid: bool,
    },
    SetTransaction(Vec<TransactionMode>),
    /// `EXPLAIN [ANALYZE] statement` (DB 46, JAM-773). `span` covers `EXPLAIN [ANALYZE]`.
    Explain {
        analyze: bool,
        span: Span,
        body: Id<Statement>,
    },
}

// ---------------------------------------------------------------------------------------------------------------
// Queries

/// `Query ::= WithClause? QuerySource PipeStep*`.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub with: Vec<CommonTable>,
    pub source: QuerySource,
    pub pipes: Vec<Id<PipeStep>>,
}

/// Where a query's rows come from.
#[derive(Debug, Clone, PartialEq)]
pub enum QuerySource {
    /// `FROM source`.
    From(Id<TableRef>),
    /// `VALUES (row), ...`.
    Values(Vec<ValuesRow>),
    /// `MATCH ...`: the start nodes of a graph read.
    Match(MatchStep),
}

/// `ValuesRow`: its items, each with the column name it gives, if any.
#[derive(Debug, Clone, PartialEq)]
pub struct ValuesRow {
    pub span: Span,
    pub items: Vec<(Id<Expr>, Option<Ident>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetOp {
    Union,
    Except,
    Intersect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetQuantifier {
    All,
    Distinct,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    Star(Span),
    Expr {
        expr: Id<Expr>,
        alias: Option<Ident>,
    },
}

/// `CommonTable ::= Identifier ('(' IdentifierList ')')? 'AS' '(' Query ')'`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommonTable {
    pub name: Ident,
    pub columns: Vec<Ident>,
    pub query: Id<Query>,
}

/// `GroupItem` and `GroupingElement`.
#[derive(Debug, Clone, PartialEq)]
pub enum GroupingElement {
    Rollup(Vec<Id<Expr>>),
    Cube(Vec<Id<Expr>>),
    Sets(Vec<GroupingElement>),
    /// A key: an `AggregateItem` in `GroupItem`, an expression in `GroupingElement`.
    Item(AggregateItem),
    /// `()`: the empty grouping set, one group of every row (DB 42 decision 14).
    Empty,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowSpec {
    pub partition_by: Vec<Id<Expr>>,
    pub order_by: Vec<SortSpec>,
    pub frame: Option<Frame>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// `ROWS`, `RANGE` or `GROUPS`.
    pub units: Kw,
    pub start: FrameBound,
    pub end: Option<FrameBound>,
    /// `CURRENT ROW` as [`Kw::Current`], `GROUP`, `TIES`, or `NO OTHERS` as [`Kw::No`].
    pub exclude: Option<Kw>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FrameBound {
    UnboundedPreceding,
    UnboundedFollowing,
    CurrentRow,
    Preceding(Id<Expr>),
    Following(Id<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SortSpec {
    pub expr: Id<Expr>,
    /// `Some(true)` for `ASC`, `Some(false)` for `DESC`.
    pub ascending: Option<bool>,
    /// `Some(true)` for `NULLS FIRST`.
    pub nulls_first: Option<bool>,
}

// ---------------------------------------------------------------------------------------------------------------
// Tables

#[derive(Debug, Clone, PartialEq)]
pub struct Alias {
    pub name: Ident,
    pub columns: Vec<Ident>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableSample {
    pub method: Ident,
    pub size: Id<Expr>,
    /// `PERCENT` or `ROWS`.
    pub unit: Option<Kw>,
    pub repeatable: Option<Id<Expr>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
    Cross,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JoinSpec {
    On(Id<Expr>),
    Using {
        columns: Vec<Ident>,
        alias: Option<Ident>,
    },
}

/// `FromSource` and `JoinSource`.
#[derive(Debug, Clone, PartialEq)]
pub enum TableRef {
    Named {
        name: Name,
        alias: Option<Alias>,
    },
    /// A subquery, `[LATERAL] (query) [alias]` (`LATERAL` only in a join step).
    Derived {
        lateral: bool,
        query: Id<Query>,
        alias: Option<Alias>,
    },
    GraphTable {
        table: Id<GraphTable>,
        alias: Option<Alias>,
    },
}

// ---------------------------------------------------------------------------------------------------------------
// Pipe steps

#[derive(Debug, Clone, PartialEq)]
pub struct AggregateItem {
    pub expr: Id<Expr>,
    pub alias: Option<Ident>,
    pub ascending: Option<bool>,
    pub nulls_first: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PipeSetOperation {
    pub op: SetOp,
    /// `LEFT` or `FULL` before the operator, for outer set operations.
    pub outer: Option<Kw>,
    /// `None`: none was written, which means `DISTINCT`.
    pub quantifier: Option<SetQuantifier>,
    /// `BY NAME`, with the columns of `ON (...)`.
    pub by_name: Option<Vec<Ident>>,
    pub queries: Vec<Id<Query>>,
}

/// `UnpivotSource`: a column or a group of columns, with an optional label.
#[derive(Debug, Clone, PartialEq)]
pub struct UnpivotSource {
    pub columns: Vec<Ident>,
    pub label: Option<Literal>,
}

/// `EXPORT DATA TO` target.
#[derive(Debug, Clone, PartialEq)]
pub enum ExportTarget {
    String(Literal),
    Param(Param),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PipeStep {
    Select {
        quantifier: Option<SetQuantifier>,
        items: Vec<SelectItem>,
    },
    Extend(Vec<SelectItem>),
    Set(Vec<(Ident, Id<Expr>)>),
    Drop(Vec<Ident>),
    Rename(Vec<(Ident, Ident)>),
    As(Ident),
    Where(Id<Expr>),
    Aggregate {
        items: Vec<AggregateItem>,
        group_by: Vec<GroupingElement>,
        /// `GROUP AND ORDER BY`.
        and_order: bool,
    },
    Distinct,
    Join {
        kind: JoinKind,
        natural: bool,
        outer: bool,
        table: Id<TableRef>,
        spec: Option<JoinSpec>,
    },
    SetOperation(PipeSetOperation),
    OrderBy(Vec<SortSpec>),
    Limit {
        limit: Id<Expr>,
        offset: Option<Id<Expr>>,
    },
    /// `VERSIONS n`: the newest `n` cells of each (row key, qualifier) of a wide-column table (DB 18 decision 262).
    Versions(Id<Expr>),
    TableSample(TableSample),
    With(Vec<CommonTable>),
    Pivot {
        aggregates: Vec<(Id<Expr>, Option<Ident>)>,
        for_: Id<Expr>,
        values: Vec<(Id<Expr>, Option<Ident>)>,
        alias: Option<Alias>,
    },
    Unpivot {
        /// `Some(true)` for `INCLUDE NULLS`.
        include_nulls: Option<bool>,
        columns: Vec<Ident>,
        name: Ident,
        sources: Vec<UnpivotSource>,
        alias: Option<Alias>,
    },
    MatchRecognize {
        spec: Box<RowPatternRecognition>,
        alias: Option<Alias>,
    },
    Unnest {
        outer: bool,
        expr: Id<Expr>,
        alias: Ident,
        ordinality: Option<Ident>,
    },
    /// `ANCESTORS OF` / `DESCENDANTS OF`.
    Hierarchy {
        ancestors: bool,
        of: Id<Expr>,
        inclusive: bool,
        alias: Ident,
        depth_alias: Option<Ident>,
        max_depth: Option<Id<Expr>>,
    },
    RecursiveUnion {
        quantifier: SetQuantifier,
        by_name: bool,
        body: RecursiveBody,
        alias: Option<Ident>,
    },
    Assert(Vec<Id<Expr>>),
    Describe,
    If {
        branches: Vec<(Id<Expr>, Vec<Id<PipeStep>>)>,
        else_: Option<Vec<Id<PipeStep>>>,
    },
    Tee(Vec<Vec<Id<PipeStep>>>),
    Fork(Vec<Vec<Id<PipeStep>>>),
    Finish,
    CreateTable(Id<CreateTable>),
    ExportData {
        to: ExportTarget,
        format: Ident,
        overwrite: bool,
        compression: Option<Ident>,
    },
    Change(ChangeStep),
    /// `[OPTIONAL] MATCH ...`.
    Match {
        optional: bool,
        step: MatchStep,
    },
    /// `[OPTIONAL] FOLLOW hop`.
    Follow {
        optional: bool,
        hop: Hop,
    },
    /// `[OPTIONAL] REACH ...`.
    Reach {
        optional: bool,
        step: Box<ReachStep>,
    },
    /// `USE graph`.
    Use(Name),
    GraphWrite(GraphWrite),
}

#[derive(Debug, Clone, PartialEq)]
pub enum RecursiveBody {
    Query(Id<Query>),
    Steps(Vec<Id<PipeStep>>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct RowPatternRecognition {
    pub partition_by: Vec<Id<Expr>>,
    pub order_by: Vec<SortSpec>,
    pub measures: Vec<(Id<Expr>, Ident)>,
    pub rows_per_match: Option<RowsPerMatch>,
    pub after_match: Option<AfterMatchSkip>,
    /// `INITIAL` or `SEEK`.
    pub mode: Option<Kw>,
    pub pattern: RowPattern,
    pub subsets: Vec<(Ident, Vec<Ident>)>,
    pub define: Vec<(Ident, Id<Expr>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RowsPerMatch {
    One,
    /// `ALL ROWS PER MATCH` with `SHOW`/`OMIT` (`EMPTY MATCHES`) or `WITH` (`UNMATCHED ROWS`).
    All(Option<Kw>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AfterMatchSkip {
    PastLastRow,
    ToNextRow,
    /// `TO [FIRST | LAST] x`.
    To {
        position: Option<Kw>,
        variable: Ident,
    },
}

/// A row pattern: alternatives of flat item sequences (the binder checks quantifier placement, CQ-SYN-0006).
#[derive(Debug, Clone, PartialEq)]
pub struct RowPattern {
    pub span: Span,
    pub alternatives: Vec<Vec<RowPatternItem>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RowPatternItem {
    Variable(Ident),
    /// `$`.
    End(Span),
    /// `^`.
    Start(Span),
    Group(Option<RowPattern>),
    Permute(Vec<RowPattern>),
    /// `*`, `+` or `?`.
    Quantifier(Span, char),
    /// `{- pattern -}`.
    Exclusion(RowPattern),
    /// `{n}`, `{n,}`, `{n,m}`, `{,m}`.
    Bounds {
        span: Span,
        min: Option<Span>,
        comma: bool,
        max: Option<Span>,
    },
}

// ---------------------------------------------------------------------------------------------------------------
// Data change

/// `ChangeStep`.
#[derive(Debug, Clone, PartialEq)]
pub enum ChangeStep {
    /// `INSERT INTO t [(cols)]`.
    Insert {
        table: Name,
        columns: Vec<Ident>,
    },
    /// `UPDATE SET ...`.
    Update(Vec<SetClause>),
    Delete,
    /// `MERGE INTO t [alias] ON e WHEN ...`.
    Merge {
        target: Name,
        alias: Option<Alias>,
        on: Id<Expr>,
        whens: Vec<MergeWhen>,
    },
    /// `UPSERT INTO t [ON KEY (cols)]`.
    Upsert {
        table: Name,
        key: Option<Vec<Ident>>,
    },
}

/// `SetClause`: `a.b = e` or `(a, b) = e`.
#[derive(Debug, Clone, PartialEq)]
pub enum SetClause {
    Path {
        target: Vec<Ident>,
        value: Id<Expr>,
    },
    Row {
        targets: Vec<Ident>,
        value: Id<Expr>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MergeWhen {
    pub matched: bool,
    pub and: Option<Id<Expr>>,
    pub action: MergeAction,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MergeAction {
    Update(Vec<SetClause>),
    Delete,
    Insert {
        columns: Vec<Ident>,
        /// `None` for `DEFAULT VALUES`.
        values: Option<Vec<Id<Expr>>>,
    },
}

// ---------------------------------------------------------------------------------------------------------------
// Graphs

/// `MatchStep ::= 'MATCH' ('ON' Name)? 'NODE' Identifier NodeFilter`.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchStep {
    pub span: Span,
    pub graph: Option<Name>,
    pub node: Ident,
    pub filter: NodeFilter,
}

/// `NodeFilter ::= ('IS' LabelExpression)? ('WHERE' Expr)?`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NodeFilter {
    pub labels: Option<Id<LabelExpr>>,
    pub where_: Option<Id<Expr>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Out,
    In,
    Either,
}

/// `Hop`: one edge and the node at its other end.
#[derive(Debug, Clone, PartialEq)]
pub struct Hop {
    pub span: Span,
    pub direction: Direction,
    pub labels: Id<LabelExpr>,
    pub edge: Option<Ident>,
    pub edge_where: Option<Id<Expr>>,
    pub to: Ident,
    pub to_filter: NodeFilter,
}

/// `ReachStep`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReachStep {
    pub span: Span,
    pub selection: Option<PathSelection>,
    pub repetition: Option<PathRepetition>,
    pub unit: RepeatUnit,
    pub bounds: Bounds,
    pub each: Vec<EachFilter>,
    pub to: Ident,
    pub to_labels: Option<Id<LabelExpr>>,
    /// `AS p`: the path.
    pub path: Option<Ident>,
    pub where_: Option<Id<Expr>>,
}

/// What REACH repeats.
#[derive(Debug, Clone, PartialEq)]
pub enum RepeatUnit {
    /// `direction labels`: one edge.
    Edge {
        direction: Direction,
        labels: Id<LabelExpr>,
    },
    /// `(FOLLOW hop |> FOLLOW hop ...)`.
    Hops(Vec<Hop>),
}

/// `Count ::= EXACT_NUMBER | PARAMETER`.
#[derive(Debug, Clone, PartialEq)]
pub enum Count {
    Number(Span),
    Param(Span, Param),
}

/// `Bounds`: `n TIMES`, `n TO m TIMES` or `n OR MORE TIMES`.
#[derive(Debug, Clone, PartialEq)]
pub struct Bounds {
    pub span: Span,
    pub min: Count,
    pub max: BoundMax,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BoundMax {
    /// `n TIMES`: exactly `n`.
    Same,
    To(Count),
    OrMore,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PathSelection {
    AllPaths,
    AllShortestPaths,
    AnyPath,
    AnyPaths(Count),
    ShortestPath,
    ShortestPaths(Count),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathRepetition {
    NoRepeatedNodes,
    NoRepeatedEdges,
    RepeatsAllowed,
}

/// `EACH EDGE e WHERE ...` or `EACH NODE n WHERE ...`.
#[derive(Debug, Clone, PartialEq)]
pub struct EachFilter {
    pub edge: bool,
    pub var: Ident,
    pub where_: Id<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LabelExpr {
    Or(Vec<Id<LabelExpr>>),
    And(Vec<Id<LabelExpr>>),
    Not(Id<LabelExpr>),
    Name(Ident),
    /// `ANY LABEL`.
    Any,
    /// `( labels )`.
    Parenthesized(Id<LabelExpr>),
}

/// `AddNodeRest`.
#[derive(Debug, Clone, PartialEq)]
pub struct AddNode {
    pub graph: Option<Name>,
    pub var: Ident,
    pub label: Ident,
    pub table: Option<Name>,
    pub properties: Option<Vec<(Ident, Id<Expr>)>>,
}

/// `GraphWriteStep`.
#[derive(Debug, Clone, PartialEq)]
pub enum GraphWrite {
    AddNode(AddNode),
    Connect {
        from: Ident,
        to: Ident,
        label: Ident,
        table: Option<Name>,
        properties: Option<Vec<(Ident, Id<Expr>)>>,
        alias: Option<Ident>,
    },
    Change {
        var: Ident,
        set: Vec<(Ident, Id<Expr>)>,
    },
    Disconnect(Ident),
    RemoveNode(Ident),
}

/// `GRAPH_TABLE (graph MATCH NODE n ... steps COLUMNS (...))`.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphTable {
    pub graph: Name,
    /// The start step, without `ON`.
    pub start: MatchStep,
    pub pipes: Vec<Id<PipeStep>>,
    pub columns: Vec<(Id<Expr>, Option<Ident>)>,
}

// ---------------------------------------------------------------------------------------------------------------
// Transactions and schema definition

#[derive(Debug, Clone, PartialEq)]
pub enum TransactionMode {
    /// `ISOLATION LEVEL ...`: `UNCOMMITTED`, `COMMITTED`, `REPEATABLE` or `SERIALIZABLE`.
    Isolation(Kw),
    ReadOnly,
    ReadWrite,
}

// ---------------------------------------------------------------------------------------------------------------
// Schema definition

#[derive(Debug, Clone, PartialEq)]
pub struct CreateTable {
    pub or_replace: bool,
    pub temporary: bool,
    pub if_not_exists: bool,
    pub name: Name,
    pub elements: Vec<TableElement>,
    /// `WITH (name = value, ...)`, in written order (DB 18, JAM-745); empty without `WITH`.
    pub options: Vec<TableOption>,
    /// `ON COMMIT PRESERVE ROWS` (`Some(true)`) or `DELETE ROWS`.
    pub on_commit_preserve: Option<bool>,
}

/// One table option, `name = value`, such as `MODEL = KEY_VALUE`. The binder checks both words.
#[derive(Debug, Clone, PartialEq)]
pub struct TableOption {
    pub name: Ident,
    pub value: TableOptionValue,
}

/// A table option's value: a name, or an unsigned `EXACT_NUMBER` (DB 18 decision 263).
#[derive(Debug, Clone, PartialEq)]
pub enum TableOptionValue {
    Name(Ident),
    Number(Span),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TableElement {
    Column(Id<ColumnDefinition>),
    Constraint(Id<TableConstraint>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDefinition {
    pub name: Ident,
    pub ty: Id<Type>,
    pub options: Vec<ColumnOption>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ColumnOption {
    Default(Id<Expr>),
    Generated {
        always: bool,
        /// `None` for `IDENTITY`.
        expr: Option<Id<Expr>>,
    },
    Collate(Name),
    /// `NULLABLE REASON '...'` or `ATOMIC REASON '...'`: rule 5's written reason (ORM 3, JAM-960).
    Reason {
        kind: ReasonKind,
        /// One `CHARACTER_STRING`.
        text: Literal,
    },
    Constraint {
        name: Option<Ident>,
        constraint: ColumnConstraint,
    },
}

/// What a column option's reason justifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasonKind {
    /// `NULLABLE REASON`: why the column may be null.
    Nullable,
    /// `ATOMIC REASON`: why a value of the column is kept whole (rule 5, a raw document column).
    Atomic,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ColumnConstraint {
    NotNull,
    Null,
    PrimaryKey,
    Unique,
    References(References),
    Check(Id<Expr>),
    /// `JSON SCHEMA '<$id>'` (DB 18, JAM-745): one `CHARACTER_STRING`, the registered schema's `$id`.
    JsonSchema(Literal),
}

#[derive(Debug, Clone, PartialEq)]
pub struct References {
    pub table: Name,
    pub columns: Vec<Ident>,
    pub actions: Vec<ReferentialAction>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReferentialAction {
    /// `DELETE` or `UPDATE`.
    pub on: Kw,
    /// `CASCADE`, `RESTRICT`, `NO` (ACTION), `NULL` (SET NULL) or `DEFAULT` (SET DEFAULT).
    pub action: Kw,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableConstraint {
    pub name: Option<Ident>,
    pub kind: TableConstraintKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TableConstraintKind {
    /// Each column with its direction: `Some(true)` for `ASC`, `Some(false)` for `DESC` (DB 18 decision 258).
    PrimaryKey(Vec<(Ident, Option<bool>)>),
    Unique(Vec<Ident>),
    ForeignKey {
        columns: Vec<Ident>,
        references: References,
    },
    Check(Id<Expr>),
    /// Rule 5's declarations (ORM 3, JAM-960).
    Rule5(Rule5Declaration),
}

/// `Rule5Declaration`: a fact about a table that the catalog stores and checks (DB 57).
#[derive(Debug, Clone, PartialEq)]
pub enum Rule5Declaration {
    /// `BUSINESS KEY (cols)`.
    BusinessKey(Vec<Ident>),
    /// `FUNCTIONAL DEPENDENCY (from) -> (to)`.
    FunctionalDependency { from: Vec<Ident>, to: Vec<Ident> },
    /// `MULTIVALUED DEPENDENCY (from) ->> (to)`.
    MultivaluedDependency { from: Vec<Ident>, to: Vec<Ident> },
    /// `PATH name (cols) [ALLOW SCAN 'reason']`: a declared query path, and the written reason a full scan may
    /// answer it (DB 46).
    Path {
        name: Ident,
        columns: Vec<Ident>,
        allow_scan: Option<Literal>,
    },
    /// `JOIN DEPENDENCY (cols), (cols)...`: two or more components.
    JoinDependency(Vec<Vec<Ident>>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateIndex {
    pub unique: bool,
    /// `CREATE INVERTED INDEX` (DB 18): one key part, a column with no path and no direction.
    pub inverted: bool,
    pub if_not_exists: bool,
    pub name: Ident,
    pub table: Name,
    pub columns: Vec<IndexKeyPart>,
}

/// One key part of `CREATE INDEX`: a column, or the values a path finds in one (DB 18), and its direction.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexKeyPart {
    pub column: Ident,
    pub path: Option<IndexPath>,
    pub asc: Option<bool>,
}

/// `NAVIGATE <path> AS <type>` (JAM-1057 decisions 250 and 25dh).
#[derive(Debug, Clone, PartialEq)]
pub struct IndexPath {
    pub path: DocumentPath,
    pub ty: Id<Type>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreatePropertyGraph {
    pub if_not_exists: bool,
    pub name: Name,
    pub nodes: Vec<NodeTable>,
    pub edges: Vec<EdgeTable>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeTable {
    pub table: Name,
    pub alias: Option<Ident>,
    pub key: Vec<Ident>,
    pub labels: ElementLabels,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdgeTable {
    pub table: Name,
    pub alias: Option<Ident>,
    pub key: Vec<Ident>,
    pub source: EdgeEndpoint,
    pub destination: EdgeEndpoint,
    pub labels: ElementLabels,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdgeEndpoint {
    pub key: Vec<Ident>,
    pub table: Name,
    pub columns: Vec<Ident>,
}

/// `ElementLabels`: labels each with optional properties, or properties alone.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ElementLabels {
    /// `LABEL x` (`Some`) or `DEFAULT LABEL` (`None`), each with its properties.
    pub labels: Vec<(Option<Ident>, Option<ElementProperties>)>,
    pub properties: Option<ElementProperties>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ElementProperties {
    None,
    AllColumns { except: Vec<Ident> },
    List(Vec<(Id<Expr>, Option<Ident>)>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AlterTableAction {
    AddColumn(Id<ColumnDefinition>),
    AddConstraint(Id<TableConstraint>),
    /// `DROP [COLUMN] x` or `DROP CONSTRAINT x`.
    Drop {
        constraint: bool,
        name: Ident,
        /// `CASCADE` or `RESTRICT`.
        behavior: Option<Kw>,
    },
    SetDefault {
        column: Ident,
        default: Id<Expr>,
    },
    SetNotNull(Ident),
    SetType {
        column: Ident,
        ty: Id<Type>,
    },
    DropDefault(Ident),
    DropNotNull(Ident),
    RenameColumn {
        from: Ident,
        to: Ident,
    },
    RenameTable(Name),
    RenameConstraint {
        from: Ident,
        to: Ident,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum AlterGraphAction {
    AddNodeTables(Vec<NodeTable>),
    AddEdgeTables(Vec<EdgeTable>),
    DropTables {
        edges: bool,
        tables: Vec<Name>,
        behavior: Option<Kw>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Drop {
    Table {
        if_exists: bool,
        name: Name,
        behavior: Option<Kw>,
    },
    Index {
        if_exists: bool,
        name: Name,
    },
    PropertyGraph {
        if_exists: bool,
        name: Name,
        behavior: Option<Kw>,
    },
    Schema {
        if_exists: bool,
        name: Name,
    },
    /// `DROP JSON SCHEMA [IF EXISTS] '<$id>'` (DB 18, JAM-745).
    JsonSchema {
        if_exists: bool,
        /// One `CHARACTER_STRING`: the schema's `$id`.
        id: Literal,
    },
}

// ---------------------------------------------------------------------------------------------------------------
// Expressions

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Or,
    Xor,
    And,
    Eq,
    /// `<>`.
    NotEq,
    /// `!=`.
    BangEq,
    Lt,
    Gt,
    LtEq,
    GtEq,
    Overlaps,
    Add,
    Sub,
    Concat,
    Mul,
    Div,
    Mod,
}

impl BinaryOp {
    pub fn text(self) -> &'static str {
        match self {
            BinaryOp::Or => "OR",
            BinaryOp::Xor => "XOR",
            BinaryOp::And => "AND",
            BinaryOp::Eq => "=",
            BinaryOp::NotEq => "<>",
            BinaryOp::BangEq => "!=",
            BinaryOp::Lt => "<",
            BinaryOp::Gt => ">",
            BinaryOp::LtEq => "<=",
            BinaryOp::GtEq => ">=",
            BinaryOp::Overlaps => "OVERLAPS",
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Concat => "||",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Mod => "%",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Plus,
    Minus,
    Not,
    /// `LEVEL OF` (hierarchies).
    LevelOf,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IsTest {
    Null,
    True,
    False,
    Unknown,
    /// A label test: `IS Customer` or `IS (labels)`.
    Labeled(Id<LabelExpr>),
    Typed(Id<Type>),
    DistinctFrom(Id<Expr>),
    /// `SOURCE OF`, `DESTINATION OF`, `ANCESTOR OF`, `DESCENDANT OF`: the word.
    Of(Kw, Id<Expr>),
}

/// `CallTail`'s arguments.
#[derive(Debug, Clone, PartialEq)]
pub enum CallArgs {
    /// `f(*)`.
    Star,
    List {
        quantifier: Option<SetQuantifier>,
        args: Vec<Id<Expr>>,
        order_by: Vec<SortSpec>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// The object a method is called on (`v.m(x)`), or the schema-qualified prefix (`s.f(x)`).
    pub target: Option<Id<Expr>>,
    pub name: Ident,
    pub args: CallArgs,
    pub filter: Option<Id<Expr>>,
    pub within_group: Vec<SortSpec>,
    pub over: Option<Box<WindowSpec>>,
    /// `Some(true)` for `RESPECT NULLS`, `Some(false)` for `IGNORE NULLS`.
    pub respect_nulls: Option<bool>,
}

/// `DocumentPath`.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentPath {
    pub span: Span,
    /// `LAX` or `STRICT`.
    pub mode: Option<Kw>,
    pub steps: Vec<DocumentStep>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DocumentStep {
    Member(Ident),
    Wildcard,
    Subscript(DocumentSubscript),
}

/// `DocumentIndex ::= Additive ('TO' Additive)?`: an index, or a range of indexes.
pub type DocumentIndex = (Id<Expr>, Option<Id<Expr>>);

#[derive(Debug, Clone, PartialEq)]
pub struct DocumentSubscript {
    /// `None` for `*`.
    pub indexes: Option<Vec<DocumentIndex>>,
    pub filter: Option<Id<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IntervalQualifier {
    pub start: Kw,
    pub start_precision: Option<Span>,
    pub end: Option<Kw>,
    pub end_precision: Option<Span>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Literal(Literal),
    Param(Param),
    /// `@`, the element in a NAVIGATE filter.
    At,
    /// A column, variable or other name.
    Name(Ident),
    Call(Box<Call>),
    /// `GROUPING(e, …)`: which of the grouping keys `e, …` the current grouping set aggregates away, as a bitmask
    /// (ISO; DB 42 decision 14).
    Grouping(Vec<Id<Expr>>),
    Member {
        base: Id<Expr>,
        field: Ident,
    },
    /// `x.*`.
    MemberStar(Id<Expr>),
    Subscript {
        base: Id<Expr>,
        index: Id<Expr>,
    },
    /// `AT TIME ZONE z`, or `AT LOCAL` (`zone: None`).
    AtTimeZone {
        base: Id<Expr>,
        zone: Option<Id<Expr>>,
    },
    Collate {
        base: Id<Expr>,
        collation: Name,
    },
    Unary {
        op: UnaryOp,
        operand: Id<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Id<Expr>,
        right: Id<Expr>,
    },
    /// `x = ALL (query)` and the other comparisons with `ALL`, `ANY` or `SOME`.
    Quantified {
        op: BinaryOp,
        left: Id<Expr>,
        quantifier: Kw,
        query: Id<Query>,
    },
    Is {
        expr: Id<Expr>,
        not: bool,
        test: IsTest,
    },
    Between {
        expr: Id<Expr>,
        not: bool,
        /// `ASYMMETRIC` or `SYMMETRIC`.
        symmetry: Option<Kw>,
        low: Id<Expr>,
        high: Id<Expr>,
    },
    In {
        expr: Id<Expr>,
        not: bool,
        set: Id<Expr>,
    },
    /// `LIKE`, `SIMILAR TO`, `LIKE_REGEX`: the operator as its first word, and `ESCAPE` or `FLAG`.
    Like {
        expr: Id<Expr>,
        not: bool,
        op: Kw,
        pattern: Id<Expr>,
        escape: Option<Id<Expr>>,
    },
    Has {
        expr: Id<Expr>,
        not: bool,
        path: DocumentPath,
    },
    Navigate {
        base: Id<Expr>,
        path: DocumentPath,
        ty: Option<Id<Type>>,
    },
    /// `( ... )`: one expression, or a row of several.
    Parenthesized(Vec<Id<Expr>>),
    /// A scalar subquery `(FROM ...)`.
    Subquery(Id<Query>),
    /// `[a, b]`.
    List(Vec<Id<Expr>>),
    /// `ARRAY [a, b]`.
    Array(Vec<Id<Expr>>),
    /// `ARRAY (query)`.
    ArrayQuery(Id<Query>),
    /// `{k: v, ...}`.
    Record(Vec<(Ident, Id<Expr>)>),
    Row(Vec<Id<Expr>>),
    Case {
        operand: Option<Id<Expr>>,
        whens: Vec<(Id<Expr>, Id<Expr>)>,
        else_: Option<Id<Expr>>,
    },
    /// `CAST(expr AS ty)`, or `expr::ty` (`colons`).
    Cast {
        expr: Id<Expr>,
        ty: Id<Type>,
        colons: bool,
    },
    /// `DOCUMENT(text)`.
    Document(Id<Expr>),
    /// `CURRENT_DATE`, `CURRENT_TIME`, `CURRENT_TIMESTAMP`, `LOCALTIME`, `LOCALTIMESTAMP`.
    CurrentDatetime(Kw),
    /// `DATE '...'`, `TIME`, `TIMESTAMP`: the word and the string, if written.
    Typed {
        ty: Kw,
        value: Option<Literal>,
    },
    Interval {
        value: Literal,
        qualifier: IntervalQualifier,
    },
    Exists(Id<Query>),
    Default,
}

// ---------------------------------------------------------------------------------------------------------------
// Types

/// `Type`: a base type and its `ARRAY`/`MULTISET` suffixes.
#[derive(Debug, Clone, PartialEq)]
pub struct Type {
    pub base: BaseType,
    /// `ARRAY [n]` (`Some(Some(n))` for a bound) or `MULTISET` (`None`), in order.
    pub suffixes: Vec<Option<Option<Span>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BaseType {
    /// A type named by keywords, such as `INT`, `DOUBLE PRECISION`, `CHARACTER VARYING`, with its numeric arguments
    /// (lengths, precisions and scales) and, for TIME and TIMESTAMP, whether `WITH TIME ZONE` (`Some(true)`) or
    /// `WITHOUT TIME ZONE` was written.
    Named {
        words: Vec<Kw>,
        args: Vec<Span>,
        time_zone: Option<bool>,
    },
    Interval(Option<IntervalQualifier>),
    Row(Vec<(Ident, Id<Type>)>),
}
