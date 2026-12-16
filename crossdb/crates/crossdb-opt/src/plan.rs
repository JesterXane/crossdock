//! The physical plan arena (DB 46 decision 17): a tree of plan nodes, each pointing at the IR node it implements.
//! The IR and its text format stay unchanged; DB 41 lowers from this tree, and [`crate::rows`] prints it as
//! `crossdb-plan/3` rows (wiki CrossDB-Plan-Format).
//!
//! The plan is a tree, not the IR's DAG: an IR node shared by two parents (a `WITH` query referenced twice) is
//! planned once per parent, each copy with the predicates that reach it there (decision 32).

use crossdb_ir::op::QName;
use crossdb_ir::{ColId, ExprId, NodeId};

/// A plan node's id: its index in [`Plan::nodes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlanId(pub(crate) u32);

impl PlanId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// How a table is read (wiki CrossDB-Plan-Format, "Access").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    FullScan,
    IndexSeek,
    IndexRange,
    /// Every row, through an index in its key order (version 2, DB 42 decision 17).
    IndexScan,
}

impl Method {
    /// The `access` column's value.
    pub fn name(self) -> &'static str {
        match self {
            Method::FullScan => "full-scan",
            Method::IndexSeek => "index-seek",
            Method::IndexRange => "index-range",
            Method::IndexScan => "index-scan",
        }
    }
}

/// What `SCAN POLICY FORBID` does with an access (wiki CrossDB-Plan-Format, "Scan check"; decision 28).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanCheck {
    Indexed,
    NotChecked,
    Exempt,
    Refused,
}

impl ScanCheck {
    /// The `scan_check` column's value.
    pub fn name(self) -> &'static str {
        match self {
            ScanCheck::Indexed => "indexed",
            ScanCheck::NotChecked => "not-checked",
            ScanCheck::Exempt => "exempt",
            ScanCheck::Refused => "refused",
        }
    }
}

/// One read of one table: the access path the planner chose (wiki CrossDB-CrossQL-Reference, "Access paths").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    /// The table, as its name parts.
    pub table: Vec<String>,
    pub method: Method,
    /// The index or key read: its name, or `PRIMARY KEY` / `UNIQUE (a, b)` for an unnamed key (decision 25).
    pub index: Option<String>,
    /// The table positions of the index columns used, in index order; for a range, the last one has the range; for
    /// an index scan, every column of the index.
    pub seek_columns: Vec<usize>,
    /// Their names, in the same order.
    pub seek_names: Vec<String>,
    /// Every column of the index read, in index order: the key order its rows come in (DB 42 decision 17). Empty
    /// for a full scan.
    pub index_columns: Vec<usize>,
    /// The conjuncts the seek or range applies (decision 29).
    pub predicate: Vec<ExprId>,
    /// The other conjuncts that reach the read and read only its columns and values known before it: the executor
    /// applies them to each row as it reads it (DB 42 decision 25). The `Filter` above still applies them, so this
    /// changes how many rows reach the operators between, never the result. Not in the plan rows.
    pub filter: Vec<ExprId>,
    pub check: ScanCheck,
    /// For [`ScanCheck::Exempt`]: the exempt path's name and its reason.
    pub exemption: Option<(String, String)>,
    /// The equality columns the read has, by name in table order: what CQ-PLAN-0001 says an index needs.
    pub equality_names: Vec<String>,
    /// For a read through a path or inverted index (DB 18 decisions 280 to 282 and 287): its document key part's
    /// seek. Then `seek_columns` holds the column parts sought before it, `index_columns` is empty (the read
    /// promises no order) and the index is found by its name.
    pub doc: Option<DocSeek>,
}

/// The seek on a path or inverted index's document key part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocSeek {
    /// The key part's position among the index's key parts; for an inverted index, its leaf path's (0).
    pub at: usize,
    /// The DOCUMENT or JSON column.
    pub column: usize,
    /// For an inverted index: the stored leaf paths sought, in the order the plan's `seeks` column lists them.
    /// Empty for a path index.
    pub paths: Vec<String>,
    /// The comparison: `Eq` seeks the value, any other a range bounded by it.
    pub op: crate::docindex::Op,
    pub value: DocValue,
    /// The path key part's type; `ANY` for an inverted index's value.
    pub ty: crossdb_types::ty::Type,
}

/// The value a document key part is sought with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocValue {
    /// The other operand of a `NAVIGATE` comparison (a value known before the read), or a `HAS` filter's literal
    /// (JAM-1057 decisions 25df and 25dl).
    Expr(ExprId),
}

/// What a plan node does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanOp {
    /// An IR node kept as it is: its row is named by the IR operator.
    Logical(NodeId),
    /// An IR `Scan`, with its access path.
    Scan { ir: NodeId, access: Access },
    /// An IR `Join` whose inner input is read through an index seek on the other input's columns.
    IndexNestedLoopJoin {
        ir: NodeId,
        /// The inner input's position among the node's inputs (0 or 1).
        inner: usize,
    },
    /// An IR `Join` whose inputs both arrive ordered on its equality columns (version 2, DB 42 decision 1).
    MergeJoin {
        ir: NodeId,
        /// The equality pairs, in the order both inputs are sorted by: (left column, right column).
        keys: Vec<(ColId, ColId)>,
        /// Each pair's direction and NULL placement: (descending, NULLs first).
        dirs: Vec<(bool, bool)>,
    },
    /// One join of a flattened chain of inner and cross joins, in the order DB 42 decision 26 chose: the join of its
    /// two inputs on `conjs` (the chain's `ON` conjuncts and the conjuncts from above whose columns both inputs
    /// together first provide). Equalities between the inputs are hash-join keys. With `lookup`, the right input is
    /// read once per left row, through an index seek on the left row's values. Its rows are the left input's
    /// columns, then the right's; `ir` is the chain's top `Join`. Its row is a `Join` or `IndexNestedLoopJoin` row.
    ChainJoin {
        ir: NodeId,
        conjs: Vec<ExprId>,
        lookup: bool,
    },
    /// An IR `Aggregate` whose input arrives ordered on its grouping columns (version 2, DB 42 decision 1).
    SortedAggregate { ir: NodeId },
    /// One read of one element table by a `Match` (decision 26). It has no inputs.
    ElementScan {
        /// The `Match` node.
        ir: NodeId,
        /// The pattern element's column.
        element: ColId,
        access: Access,
        /// The path pattern it reads for, by position in the `Match` (DB 18): what the executor starts each path
        /// pattern's search from. Not in the plan rows.
        path: usize,
        /// Whether it reads the path pattern's first element: the search's start candidates.
        start: bool,
        /// Whether the path pattern is read from its last element.
        reversed: bool,
    },
}

/// One plan node: what it does and its inputs, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanNode {
    pub op: PlanOp,
    pub inputs: Vec<PlanId>,
}

impl PlanNode {
    /// The node's access path, for a `Scan` or `ElementScan`.
    pub fn access(&self) -> Option<&Access> {
        match &self.op {
            PlanOp::Scan { access, .. } | PlanOp::ElementScan { access, .. } => Some(access),
            _ => None,
        }
    }
}

/// The physical plan of one statement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub(crate) nodes: Vec<PlanNode>,
    pub(crate) roots: Vec<PlanId>,
    /// The order each node delivers its rows in (DB 42 decision 17), by [`PlanId`].
    pub(crate) orders: Vec<crate::build::Order>,
    /// The property graphs the plan reads, as the catalog held them when it was planned (DB 18 decision 245).
    pub(crate) graphs: Vec<PlanGraph>,
}

/// A property graph a plan reads: its name, graph ID and definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanGraph {
    pub name: QName,
    pub id: u64,
    pub graph: std::sync::Arc<crossdb_catalog::PropertyGraph>,
    /// Each element table's column names, vertex tables first, then edge tables: how `element_key(x, 'table',
    /// 'column')` finds a key column.
    pub columns: Vec<Vec<String>>,
}

impl Plan {
    /// The graph `name` the plan reads.
    pub fn graph(&self, name: &QName) -> Option<&PlanGraph> {
        self.graphs.iter().find(|g| &g.name == name)
    }

    /// Every graph the plan reads.
    pub fn graphs(&self) -> &[PlanGraph] {
        &self.graphs
    }

    pub fn node(&self, id: PlanId) -> &PlanNode {
        &self.nodes[id.index()]
    }

    pub fn nodes(&self) -> impl Iterator<Item = (PlanId, &PlanNode)> {
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (PlanId(i as u32), n))
    }

    /// The order the node `id` delivers its rows in; empty when it promises none.
    pub fn order(&self, id: PlanId) -> &[crate::build::OrdCol] {
        self.orders.get(id.index()).map_or(&[], |o| o.as_slice())
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// The roots, in result order.
    pub fn roots(&self) -> &[PlanId] {
        &self.roots
    }

    /// Every access path, in pre-order from the roots.
    pub fn accesses(&self) -> Vec<&Access> {
        let mut out = Vec::new();
        for id in self.preorder() {
            if let Some(a) = self.node(id).access() {
                out.push(a);
            }
        }
        out
    }

    /// Every node in depth-first pre-order from the roots, inputs in order (decision 30).
    pub fn preorder(&self) -> Vec<PlanId> {
        let mut out = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<PlanId> = self.roots.iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            out.push(id);
            stack.extend(self.node(id).inputs.iter().rev());
        }
        out
    }
}
