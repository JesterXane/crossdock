//! The typed AST of CrossQL 1.
//!
//! Each statement has its own arena, [`Ast`]. Nodes refer to each other by [`Id`], a typed `u32` index into it, and
//! every node has a [`Span`] (`ast.span(id)`). The node types follow the grammar's rules (`grammar/crossql-1.ebnf`;
//! wiki: CrossDB-CrossQL-Reference, "Grammar"), named after them where one rule makes one node. Comments and
//! whitespace are not kept. The grammar accepts a superset of CrossQL in a few places (wiki: "Binder rules"); the AST
//! keeps what was written and the binder (DB 36) rejects what it must.
//!
//! Small closed choices of option words (a JSON behavior, a path mode) are kept as the [`Kw`] that was written, and
//! each field's documentation names the words the grammar allows there.

use std::fmt;
use std::marker::PhantomData;
use std::ops::Index;

use crate::keywords::Kw;
use crate::lex::Dialect;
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
    SetExpr,
    SelectQuery,
    TableRef,
    Expr,
    PipeStep,
    GraphPattern,
    PathPattern,
    PathExpr,
    LabelExpr,
    Simplified,
    GqlProgram,
    GqlPart,
    Type,
    JsonFunction,
    JsonTable,
    GraphTable,
    CreateTable,
    ColumnDefinition,
    TableConstraint,
    GraphTypeElement,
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

/// `CatalogName`, `GraphReference`, `SchemaReference`: a name, a catalog path or a special reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogRef {
    Name(Name),
    /// `/a/b`.
    Path {
        span: Span,
        parts: Vec<Ident>,
    },
    /// `CURRENT_GRAPH`, `CURRENT_PROPERTY_GRAPH`, `HOME_GRAPH`, `HOME_PROPERTY_GRAPH`, `HOME_SCHEMA`,
    /// `CURRENT_SCHEMA`.
    Special {
        span: Span,
        word: Kw,
    },
}

/// The kinds of `Literal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiteralKind {
    /// `StringLiteral`: one or more adjacent `'...'` (the binder checks a line break separates them).
    String,
    National,
    Unicode,
    Binary,
    Exact,
    Approximate,
    True,
    False,
    Unknown,
    Null,
}

/// A literal: its kind and the span of each token (several for adjacent strings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Literal {
    pub kind: LiteralKind,
    pub parts: Vec<Span>,
}

/// A parameter marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Param {
    /// `$name`, `$1` (its text after `$`), or GQL's `$$name` (substituted).
    Named { name: Box<str>, substituted: bool },
    /// `?`.
    Positional,
}

// ---------------------------------------------------------------------------------------------------------------
// Statements

/// A statement, with its optional `DIALECT` header.
#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    pub header: Option<DialectHeader>,
    pub body: StatementBody,
}

/// `DIALECT CROSSQL n`, `DIALECT GQL` or `DIALECT TSQL`.
#[derive(Debug, Clone, PartialEq)]
pub struct DialectHeader {
    pub span: Span,
    pub dialect: Dialect,
    /// The version after `CROSSQL` as written (the binder rejects all but 1, CQ-DIAL-0001).
    pub version: Option<Span>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StatementBody {
    Query(Id<Query>),
    /// GQL: a graph program, including GQL's INSERT, SET and DELETE.
    Gql(Id<GqlProgram>),
    Insert(Insert),
    Update(Update),
    Delete(Delete),
    Merge(Merge),
    Truncate(Name),
    CreateTable(Id<CreateTable>),
    CreateIndex(CreateIndex),
    CreatePropertyGraph(CreatePropertyGraph),
    /// GQL's CREATE [PROPERTY] GRAPH with a graph type (the binder rejects it, CQ-GRAPH-0003).
    CreateGqlGraph(CreateGqlGraph),
    CreateGraphType(CreateGraphType),
    CreateSchema {
        if_not_exists: bool,
        path: Vec<Ident>,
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
    StartTransaction {
        modes: Vec<TransactionMode>,
        then: Option<Id<GqlProgram>>,
    },
    Commit {
        chain: Option<bool>,
    },
    Rollback {
        chain: Option<bool>,
        to_savepoint: Option<Ident>,
    },
    Savepoint(Ident),
    Release(Ident),
    SetSessionDialect {
        dialect: Dialect,
        version: Option<Span>,
    },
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
        body: Box<StatementBody>,
    },
    /// GQL session commands, one or more.
    Session(Vec<SessionCommand>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Insert {
    /// `INSERT INTO t [AS a] [(cols)] source`.
    Sql {
        table: Name,
        alias: Option<Ident>,
        columns: Vec<Ident>,
        source: InsertSource,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum InsertSource {
    DefaultValues,
    Query(Id<Query>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub table: Name,
    pub alias: Option<Alias>,
    pub set: Vec<SetClause>,
    pub where_: Option<Id<Expr>>,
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
pub struct Delete {
    pub table: Name,
    pub alias: Option<Alias>,
    pub where_: Option<Id<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Merge {
    pub target: Name,
    pub alias: Option<Alias>,
    pub source: Id<TableRef>,
    pub on: Id<Expr>,
    pub whens: Vec<MergeWhen>,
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
// Queries

/// A query: `WITH`, a body of set operations, then `ORDER BY`, paging and pipe steps.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub with: Option<With>,
    pub body: Id<SetExpr>,
    pub order_by: Vec<SortSpec>,
    pub paging: Option<Paging>,
    pub pipes: Vec<Id<PipeStep>>,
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

/// `Corresponding`: `BY NAME [ON (cols)]` or `[STRICT] CORRESPONDING [BY (cols)]`.
#[derive(Debug, Clone, PartialEq)]
pub enum Corresponding {
    ByName { on: Vec<Ident> },
    Corresponding { strict: bool, by: Vec<Ident> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum SetExpr {
    Select(Id<SelectQuery>),
    /// A query that starts with `FROM` (pipe syntax).
    From(Vec<Id<TableRef>>),
    Values(Vec<Id<Expr>>),
    Table(Name),
    /// `( Query )`.
    Nested(Id<Query>),
    /// A parenthesized expression list used as a set operand, `((1, 2) UNION ...)`; the binder accepts only what is
    /// a query or a row there.
    Exprs(Vec<Id<Expr>>),
    SetOp {
        op: SetOp,
        quantifier: Option<SetQuantifier>,
        corresponding: Option<Corresponding>,
        left: Id<SetExpr>,
        right: Id<SetExpr>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectQuery {
    pub quantifier: Option<SetQuantifier>,
    pub items: Vec<SelectItem>,
    pub from: Vec<Id<TableRef>>,
    pub where_: Option<Id<Expr>>,
    pub group_by: Option<GroupBy>,
    pub having: Option<Id<Expr>>,
    pub windows: Vec<WindowDefinition>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    Star(Span),
    Expr {
        expr: Id<Expr>,
        alias: Option<Ident>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct With {
    pub span: Span,
    pub recursive: bool,
    pub tables: Vec<CommonTable>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommonTable {
    pub name: Ident,
    pub columns: Vec<Ident>,
    pub query: Id<Query>,
    pub search: Option<SearchClause>,
    pub cycle: Option<CycleClause>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchClause {
    pub depth_first: bool,
    pub by: Vec<Ident>,
    pub set: Ident,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CycleClause {
    pub columns: Vec<Ident>,
    pub set: Ident,
    /// `TO v DEFAULT d`.
    pub values: Option<(Literal, Literal)>,
    pub using: Ident,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GroupBy {
    pub quantifier: Option<SetQuantifier>,
    pub elements: Vec<GroupingElement>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GroupingElement {
    Rollup(Vec<Id<Expr>>),
    Cube(Vec<Id<Expr>>),
    Sets(Vec<GroupingElement>),
    Expr(Id<Expr>),
    /// `()`: the empty grouping set, one group of every row (DB 42 decision 14).
    Empty,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowDefinition {
    pub name: Ident,
    pub spec: WindowSpec,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowSpec {
    pub base: Option<Ident>,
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
    /// `Some(true)` for `ASC`/`ASCENDING`, `Some(false)` for `DESC`/`DESCENDING`.
    pub ascending: Option<bool>,
    /// `Some(true)` for `NULLS FIRST`.
    pub nulls_first: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Paging {
    Limit {
        limit: Id<Expr>,
        offset: Option<Id<Expr>>,
    },
    /// `OFFSET n [ROWS] [FETCH ...]`, or `SKIP n` (GQL).
    Offset {
        offset: Id<Expr>,
        fetch: Option<Fetch>,
    },
    Fetch(Fetch),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fetch {
    pub count: Option<Id<Expr>>,
    pub with_ties: bool,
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

#[derive(Debug, Clone, PartialEq)]
pub enum TableRef {
    Named {
        name: Name,
        alias: Option<Alias>,
        sample: Option<TableSample>,
    },
    /// A subquery in FROM, `[LATERAL] (query) [alias]`.
    Derived {
        lateral: bool,
        query: Id<Query>,
        alias: Option<Alias>,
    },
    /// A joined table in parentheses, `(a JOIN b ON ...) [alias]`.
    Parenthesized {
        inner: Id<TableRef>,
        alias: Option<Alias>,
    },
    Unnest {
        exprs: Vec<Id<Expr>>,
        ordinality: bool,
        alias: Option<Alias>,
    },
    JsonTable {
        table: Id<JsonTable>,
        alias: Option<Alias>,
    },
    GraphTable {
        table: Id<GraphTable>,
        alias: Option<Alias>,
    },
    Join {
        left: Id<TableRef>,
        kind: JoinKind,
        natural: bool,
        /// `OUTER` was written.
        outer: bool,
        right: Id<TableRef>,
        spec: Option<JoinSpec>,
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
    pub quantifier: SetQuantifier,
    pub corresponding: Option<Corresponding>,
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
        group_by: Vec<AggregateItem>,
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
    Match {
        optional: bool,
        graph: Option<CatalogRef>,
        pattern: Id<GraphPattern>,
    },
    Use(CatalogRef),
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
    InsertInto {
        table: Name,
        columns: Vec<Ident>,
    },
    ExportData {
        to: ExportTarget,
        format: Ident,
        overwrite: bool,
        compression: Option<Ident>,
    },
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
// Graph patterns

#[derive(Debug, Clone, PartialEq)]
pub struct GraphPattern {
    /// `REPEATABLE ELEMENT...` or `DIFFERENT EDGE...`: the first word and the rest as written.
    pub match_mode: Option<(Kw, Kw)>,
    pub paths: Vec<Id<PathPattern>>,
    pub keep: Option<PathPrefix>,
    pub where_: Option<Id<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathPattern {
    pub variable: Option<Ident>,
    pub prefix: Option<PathPrefix>,
    pub expr: Id<PathExpr>,
}

/// `PathPrefix`: a search prefix (`ALL`, `ANY`, `SHORTEST`) and/or a path mode.
#[derive(Debug, Clone, PartialEq)]
pub struct PathPrefix {
    pub span: Span,
    /// `ALL`, `ANY` or `SHORTEST`.
    pub search: Option<Kw>,
    /// `ALL SHORTEST`, `ANY SHORTEST`.
    pub shortest: bool,
    pub count: Option<Span>,
    /// `WALK`, `TRAIL`, `SIMPLE` or `ACYCLIC`.
    pub mode: Option<Kw>,
    /// `GROUP` or `GROUPS` after `SHORTEST k`.
    pub groups: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeDirection {
    /// `-[ ]->`, `->`.
    Right,
    /// `<-[ ]-`, `<-`.
    Left,
    /// `~[ ]~`, `~`.
    Undirected,
    /// `<-[ ]->`, `<->`.
    LeftOrRight,
    /// `<~[ ]~`, `<~`.
    LeftOrUndirected,
    /// `~[ ]~>`, `~>`.
    UndirectedOrRight,
    /// `-[ ]-`, `-`.
    Any,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ElementFiller {
    pub variable: Option<Ident>,
    pub labels: Option<Id<LabelExpr>>,
    pub where_: Option<Id<Expr>>,
    pub properties: Option<Vec<(Ident, Id<Expr>)>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GraphQuantifier {
    Star,
    Plus,
    Question,
    Bounds {
        min: Option<Span>,
        comma: bool,
        max: Option<Span>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum PathExpr {
    /// `a | b` (path union) and `a |+| b` (multiset alternation), left to right.
    Union {
        terms: Vec<Id<PathExpr>>,
        /// For each operator: `true` for `|+|`.
        multiset: Vec<bool>,
    },
    Concat(Vec<Id<PathExpr>>),
    Quantified {
        inner: Id<PathExpr>,
        quantifier: GraphQuantifier,
    },
    Node(ElementFiller),
    Edge {
        direction: EdgeDirection,
        /// `None` for an abbreviated edge (`->`, `-`).
        filler: Option<ElementFiller>,
    },
    /// `-/ :A :B /->`.
    SimplifiedEdge {
        direction: EdgeDirection,
        contents: Id<Simplified>,
    },
    Parenthesized {
        variable: Option<Ident>,
        mode: Option<(Kw, Option<Kw>)>,
        expr: Id<PathExpr>,
        where_: Option<Id<Expr>>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum LabelExpr {
    Or(Vec<Id<LabelExpr>>),
    And(Vec<Id<LabelExpr>>),
    Not(Id<LabelExpr>),
    Name(Ident),
    /// `%`.
    Wildcard,
}

/// Simplified path contents.
#[derive(Debug, Clone, PartialEq)]
pub enum Simplified {
    Union {
        terms: Vec<Id<Simplified>>,
        multiset: Vec<bool>,
    },
    Concat(Vec<Id<Simplified>>),
    Conjunction(Vec<Id<Simplified>>),
    Quantified {
        inner: Id<Simplified>,
        quantifier: GraphQuantifier,
    },
    /// A label or group with an optional direction override (`<`, `<~`, `~`, `-`), negation and `>`.
    Tertiary {
        /// `<` (left), `<~`, `~` or `-` before the label.
        prefix: Option<EdgeDirection>,
        negated: bool,
        label: Option<Ident>,
        group: Option<Id<Simplified>>,
        right: bool,
    },
}

/// SQL/PGQ `GRAPH_TABLE (graph MATCH pattern COLUMNS (...))`.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphTable {
    pub graph: CatalogRef,
    pub pattern: Id<GraphPattern>,
    pub columns: Vec<(Id<Expr>, Option<Ident>)>,
}

// ---------------------------------------------------------------------------------------------------------------
// GQL

#[derive(Debug, Clone, PartialEq)]
pub struct GqlProgram {
    pub at: Option<CatalogRef>,
    pub bindings: Vec<BindingDefinition>,
    pub block: GqlBlock,
    pub pipes: Vec<Id<PipeStep>>,
    /// `COMMIT` or `ROLLBACK` at the end.
    pub end: Option<Kw>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BindingDefinition {
    Graph {
        property: bool,
        name: Ident,
        graph: CatalogRef,
    },
    Table {
        name: Ident,
        body: Box<GqlProcedureBody>,
    },
    Value {
        name: Ident,
        ty: Option<Id<Type>>,
        value: Id<Expr>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct GqlProcedureBody {
    pub at: Option<CatalogRef>,
    pub bindings: Vec<BindingDefinition>,
    pub block: GqlBlock,
}

/// `GqlStatementBlock`: linear queries joined by set operators or `OTHERWISE`, and chained with `NEXT`.
#[derive(Debug, Clone, PartialEq)]
pub struct GqlBlock {
    pub segments: Vec<GqlSegment>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GqlSegment {
    /// The `YIELD` after `NEXT`.
    pub yield_: Vec<(Ident, Option<Ident>)>,
    pub first: Vec<Id<GqlPart>>,
    pub rest: Vec<(QueryConjunction, Vec<Id<GqlPart>>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QueryConjunction {
    Set(SetOp, Option<SetQuantifier>),
    Otherwise,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchStatement {
    pub pattern: Id<GraphPattern>,
    pub yield_: Vec<Ident>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InsertPath {
    pub nodes: Vec<ElementFiller>,
    pub edges: Vec<(EdgeDirection, ElementFiller)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SetGraphItem {
    Property {
        var: Ident,
        prop: Ident,
        value: Id<Expr>,
    },
    AllProperties {
        var: Ident,
        map: Vec<(Ident, Id<Expr>)>,
    },
    Label {
        var: Ident,
        label: Ident,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum RemoveItem {
    Property { var: Ident, prop: Ident },
    Label { var: Ident, label: Ident },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReturnItems {
    NoBindings,
    Items {
        quantifier: Option<SetQuantifier>,
        /// `None` for `*`.
        items: Option<Vec<(Id<Expr>, Option<Ident>)>>,
        group_by: Option<GroupBy>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum GqlPart {
    Use(CatalogRef),
    Match(MatchStatement),
    OptionalMatch(Vec<MatchStatement>),
    OptionalCall(CallStatement),
    Let(Vec<LetDefinition>),
    For {
        var: Ident,
        source: Id<Expr>,
        /// `WITH ORDINALITY x` or `WITH OFFSET x`.
        with: Option<(Kw, Ident)>,
    },
    Filter(Id<Expr>),
    OrderBy(Vec<SortSpec>),
    Offset(Id<Expr>),
    Limit(Id<Expr>),
    Return(ReturnItems),
    Finish,
    Remove(Vec<RemoveItem>),
    Delete {
        /// `DETACH` or `NODETACH`.
        detach: Option<Kw>,
        items: Vec<Id<Expr>>,
    },
    Call(CallStatement),
    Nested(Box<GqlProcedureBody>),
    Insert(Vec<InsertPath>),
    Set(Vec<SetGraphItem>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum LetDefinition {
    Value {
        name: Ident,
        ty: Option<Id<Type>>,
        value: Id<Expr>,
    },
    Plain {
        name: Ident,
        value: Id<Expr>,
    },
}

/// `CALL [(vars)] { body }`: inline procedure calls only (rule 6).
#[derive(Debug, Clone, PartialEq)]
pub struct CallStatement {
    pub scope: Option<Vec<Ident>>,
    pub body: Box<GqlProcedureBody>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionCommand {
    Set(SessionSet),
    /// `SESSION RESET [what]`: the words as written, and the parameter when one is named.
    Reset {
        words: Vec<Kw>,
        parameter: Option<Param>,
    },
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionSet {
    Schema(CatalogRef),
    Graph {
        property: bool,
        /// A graph parameter `IF NOT EXISTS $p = g`, or the session graph.
        parameter: Option<(bool, Param)>,
        graph: CatalogRef,
    },
    TimeZone(Literal),
    Value {
        if_not_exists: bool,
        parameter: Param,
        ty: Option<Id<Type>>,
        value: Id<Expr>,
    },
    Table {
        if_not_exists: bool,
        parameter: Param,
        body: Box<GqlProcedureBody>,
    },
}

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

/// `PATH '<SQL/JSON path>' AS <type>`.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexPath {
    pub path: Literal,
    pub ty: Id<Type>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreatePropertyGraph {
    pub if_not_exists: bool,
    pub name: CatalogRef,
    pub vertices: Vec<VertexTable>,
    pub edges: Vec<EdgeTable>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VertexTable {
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
    AddVertexTables(Vec<VertexTable>),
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
        name: CatalogRef,
        behavior: Option<Kw>,
    },
    Graph {
        if_exists: bool,
        name: CatalogRef,
    },
    GraphType {
        property: bool,
        if_exists: bool,
        name: CatalogRef,
    },
    Schema {
        if_exists: bool,
        path: Vec<Ident>,
    },
    /// `DROP JSON SCHEMA [IF EXISTS] '<$id>'` (DB 18, JAM-745).
    JsonSchema {
        if_exists: bool,
        /// One `CHARACTER_STRING`: the schema's `$id`.
        id: Literal,
    },
}

/// GQL `CREATE [OR REPLACE] [PROPERTY] GRAPH name spec`.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateGqlGraph {
    pub or_replace: bool,
    pub property: bool,
    pub if_not_exists: bool,
    pub name: CatalogRef,
    pub spec: GqlGraphSpec,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GqlGraphSpec {
    /// `LIKE g`, or the graph type.
    pub like: Option<CatalogRef>,
    pub typed: bool,
    pub ty: Option<GraphTypeRef>,
    /// `AS COPY OF g`.
    pub copy_of: Option<CatalogRef>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GraphTypeRef {
    /// `ANY [PROPERTY] [GRAPH]`.
    Any,
    Nested(Vec<Id<GraphTypeElement>>),
    Named(CatalogRef),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateGraphType {
    pub or_replace: bool,
    pub property: bool,
    pub if_not_exists: bool,
    pub name: CatalogRef,
    pub source: GraphTypeSource,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GraphTypeSource {
    CopyOf(CatalogRef),
    Nested(Vec<Id<GraphTypeElement>>),
    Like(CatalogRef),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LabelsAndProperties {
    /// `LABEL x` (one), `LABELS a & b`, `: a & b` or `IS a & b`.
    pub labels: Vec<Ident>,
    /// `None` when no `{...}` was written.
    pub properties: Option<Vec<PropertyType>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropertyType {
    pub name: Ident,
    pub ty: Id<Type>,
    pub not_null: bool,
}

/// An element of a nested graph type.
#[derive(Debug, Clone, PartialEq)]
pub enum GraphTypeElement {
    Node {
        name: Option<Ident>,
        labels: LabelsAndProperties,
        alias: Option<Ident>,
    },
    Edge {
        direction: Option<EdgeDirection>,
        name: Option<Ident>,
        labels: LabelsAndProperties,
        /// A pattern edge `(a)-[...]->(b)`: the endpoint node types.
        endpoints: Option<(Id<GraphTypeElement>, Id<GraphTypeElement>)>,
        /// `CONNECTING (a -> b)`: the endpoint names and the connector as written.
        connecting: Option<(Ident, EdgeDirection, Ident)>,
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
    /// `IS JSON [VALUE | ARRAY | OBJECT | SCALAR] [WITH | WITHOUT UNIQUE [KEYS]]`.
    Json {
        kind: Option<Kw>,
        unique: Option<bool>,
    },
    Labeled(Id<LabelExpr>),
    Directed,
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
pub enum Over {
    Named(Ident),
    Spec(Box<WindowSpec>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// The object a method is called on (`v.m(x)`), or the schema-qualified prefix (`s.f(x)`).
    pub target: Option<Id<Expr>>,
    pub name: Ident,
    pub args: CallArgs,
    pub filter: Option<Id<Expr>>,
    pub within_group: Vec<SortSpec>,
    pub over: Option<Over>,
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
pub enum ExistsBody {
    Query(Id<Query>),
    Matches(Vec<MatchStatement>),
    Pattern(Id<GraphPattern>),
    Gql(Box<GqlProcedureBody>),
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
    /// `x : Label`.
    LabelTest {
        expr: Id<Expr>,
        labels: Id<LabelExpr>,
    },
    Navigate {
        base: Id<Expr>,
        path: DocumentPath,
        ty: Option<Id<Type>>,
    },
    /// `( ... )`: one expression, or a row of several.
    Parenthesized(Vec<Id<Expr>>),
    /// A subquery `(SELECT ...)`, or a parenthesized operand continued as a query (`(a) UNION ...`).
    Subquery(Id<Query>),
    /// `[a, b]` or `LIST [a, b]`.
    List {
        keyword: bool,
        items: Vec<Id<Expr>>,
    },
    Array(Vec<Id<Expr>>),
    ArrayQuery(Id<Query>),
    Path(Vec<Id<Expr>>),
    Record {
        keyword: bool,
        fields: Vec<(Ident, Id<Expr>)>,
    },
    Row(Vec<Id<Expr>>),
    Case {
        operand: Option<Id<Expr>>,
        whens: Vec<(Id<Expr>, Id<Expr>)>,
        else_: Option<Id<Expr>>,
    },
    Cast {
        expr: Id<Expr>,
        ty: Id<Type>,
    },
    Extract {
        field: Kw,
        from: Id<Expr>,
    },
    Substring {
        expr: Id<Expr>,
        from: Id<Expr>,
        for_: Option<Id<Expr>>,
    },
    Trim {
        /// `LEADING`, `TRAILING` or `BOTH`.
        side: Option<Kw>,
        chars: Option<Id<Expr>>,
        from: Id<Expr>,
    },
    Overlay {
        expr: Id<Expr>,
        placing: Id<Expr>,
        from: Id<Expr>,
        for_: Option<Id<Expr>>,
    },
    /// `CURRENT_DATE`, `CURRENT_TIME`, `CURRENT_TIMESTAMP`, `LOCALTIME`, `LOCALTIMESTAMP`.
    CurrentDatetime(Kw),
    /// `DATE '...'`, `TIME`, `TIMESTAMP`, `DATETIME`, `DURATION`: the word and the string, if written.
    Typed {
        ty: Kw,
        value: Option<Literal>,
    },
    Interval {
        value: Literal,
        qualifier: IntervalQualifier,
    },
    Exists(ExistsBody),
    /// `VALUE { ... }`.
    ValueBlock(Box<GqlProcedureBody>),
    Default,
    Json(Id<JsonFunction>),
}

// ---------------------------------------------------------------------------------------------------------------
// SQL/JSON

/// A `JsonBehavior`: `ERROR`, `NULL`, `TRUE`, `FALSE`, `UNKNOWN`, `EMPTY [ARRAY | OBJECT]` or `DEFAULT e`, then
/// `ON EMPTY` or `ON ERROR`.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonBehavior {
    pub kind: Kw,
    /// `ARRAY` or `OBJECT` after `EMPTY`.
    pub empty: Option<Kw>,
    pub default: Option<Id<Expr>>,
    pub on: Kw,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonContext {
    pub expr: Id<Expr>,
    pub format_json: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonOutputType {
    /// The type words as written, such as `VARCHAR` or `CHARACTER VARYING`.
    pub words: Vec<Kw>,
    pub length: Option<Span>,
    pub format_json: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonKeyValue {
    pub key_keyword: bool,
    pub key: Id<Expr>,
    /// `VALUE` (`true`) or `:`.
    pub value_keyword: bool,
    pub value: Id<Expr>,
    pub format_json: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonOptions {
    /// `NULL ON NULL` (`Some(true)`) or `ABSENT ON NULL`.
    pub null_on_null: Option<bool>,
    /// `WITH UNIQUE [KEYS]` (`Some(true)`) or `WITHOUT ...`.
    pub unique_keys: Option<bool>,
    pub returning: Option<JsonOutputType>,
}

/// `JsonWrapper`: `WITHOUT [ARRAY] WRAPPER` or `WITH [CONDITIONAL | UNCONDITIONAL] [ARRAY] WRAPPER`.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonWrapper {
    pub with: bool,
    pub condition: Option<Kw>,
}

/// `JsonQuotes`: `KEEP` or `OMIT` `QUOTES [ON SCALAR STRING]`.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonQuotes {
    pub keep: bool,
    pub on_scalar_string: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsonFunction {
    Value {
        context: JsonContext,
        path: Id<Expr>,
        passing: Vec<(Id<Expr>, Ident)>,
        returning: Option<Id<Type>>,
        behaviors: Vec<JsonBehavior>,
    },
    Query {
        context: JsonContext,
        path: Id<Expr>,
        passing: Vec<(Id<Expr>, Ident)>,
        returning: Option<JsonOutputType>,
        wrapper: Option<JsonWrapper>,
        quotes: Option<JsonQuotes>,
        behaviors: Vec<JsonBehavior>,
    },
    Exists {
        context: JsonContext,
        path: Id<Expr>,
        passing: Vec<(Id<Expr>, Ident)>,
        behavior: Option<JsonBehavior>,
    },
    Object {
        members: Vec<JsonKeyValue>,
        options: JsonOptions,
    },
    Array {
        elements: Vec<(Id<Expr>, bool)>,
        options: JsonOptions,
    },
    ArrayQuery {
        query: Id<Query>,
        returning: Option<JsonOutputType>,
    },
    ObjectAgg {
        member: JsonKeyValue,
        options: JsonOptions,
    },
    ArrayAgg {
        expr: Id<Expr>,
        format_json: bool,
        order_by: Vec<SortSpec>,
        options: JsonOptions,
    },
    Serialize {
        expr: Id<Expr>,
        format_json: bool,
        returning: Option<JsonOutputType>,
    },
    Scalar(Id<Expr>),
    /// `JSON(text [FORMAT JSON] [WITH UNIQUE KEYS])`.
    Parse {
        expr: Id<Expr>,
        format_json: bool,
        unique_keys: Option<bool>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonTable {
    pub context: JsonContext,
    pub path: JsonTablePath,
    pub path_name: Option<Ident>,
    pub passing: Vec<(Id<Expr>, Ident)>,
    pub columns: Vec<JsonTableColumn>,
    /// `ERROR ON ERROR`, `EMPTY [ARRAY] ON ERROR`: the first word.
    pub on_error: Option<Kw>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsonTablePath {
    String(Literal),
    Param(Param),
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsonTableColumn {
    Ordinality(Ident),
    Regular {
        name: Ident,
        ty: Id<Type>,
        format_json: bool,
        exists: bool,
        path: Option<JsonTablePath>,
        wrapper: Option<JsonWrapper>,
        quotes: Option<JsonQuotes>,
        behaviors: Vec<JsonBehavior>,
    },
    Nested {
        path: JsonTablePath,
        name: Option<Ident>,
        columns: Vec<JsonTableColumn>,
    },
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
    /// A type named by keywords, such as `INT`, `DOUBLE PRECISION`, `CHARACTER VARYING`, `ZONED DATETIME`, with
    /// its numeric arguments (lengths, precisions and scales) and, for TIME and TIMESTAMP, whether `WITH TIME ZONE`
    /// (`Some(true)`) or `WITHOUT TIME ZONE` was written.
    Named {
        words: Vec<Kw>,
        args: Vec<Span>,
        time_zone: Option<bool>,
    },
    Interval(Option<IntervalQualifier>),
    /// `DURATION (field TO field)`.
    Duration(Kw, Kw),
    Row(Vec<(Ident, Id<Type>)>),
    List(Id<Type>),
}
