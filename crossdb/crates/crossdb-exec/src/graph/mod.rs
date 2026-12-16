//! Graph reads (DB 18 decisions 235 and 240 to 248): `Match`, `Expand` and `PathSearch` over the property graphs
//! a plan reads.
//!
//! - [`PlanGraphs`] holds each graph's definition as the planner copied it (decision 245), the sources of its
//!   element tables, and how a `NODE` or `EDGE` value names a row: the graph's ID, the element table's position in
//!   the graph (vertex tables first, then edge tables) and the `row-key/1` bytes of its key (decision 243). It is
//!   the evaluator's [`GraphInfo`], so `member(#v, 'p')` reads a property of a matched element.
//! - [`nfa`] compiles a path pattern into an automaton of node checks, edge steps and markers (decision 241).
//! - [`search`] runs it from start nodes through the edge tables' adjacency (decision 242), and selects paths.
//! - [`run`] joins a graph pattern's path patterns into matches, checks the match mode, applies `KEEP` and turns
//!   each match into its output row.

pub mod nfa;
pub mod run;
pub mod search;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crossdb_catalog::{ElementTable, Ident, PropertyGraph};
use crossdb_ir::graph::LabelExpr;
use crossdb_ir::op::QName;
use crossdb_opt::Plan;
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::ty::Type;
use crossdb_types::value::{GraphElement, Value};

use crate::error::{ExecError, Result};
use crate::eval::expr::GraphInfo;
use crate::source::{AdjDir, IndexRead, ROWID, Row, RowId, TableSource, Tables};

/// An element of a graph: its element table's position in the graph and its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElemRef {
    pub table: u32,
    pub row: RowId,
}

/// One element table of a plan's graph, with its source.
pub struct ElemTable {
    pub def: ElementTable,
    pub source: Arc<dyn TableSource>,
    pub types: Vec<Type>,
    /// The key's `row-key/1` columns (ascending, NULLs first, binary order): how element values name rows.
    pub key_cols: Vec<KeyColumn>,
    pub edge: bool,
    /// The table's column names, from the plan: how `element_key` finds a key column.
    pub columns: Vec<String>,
    /// For an edge table: the positions of its source and destination vertex tables.
    pub ends: Option<(u32, u32)>,
}

/// One graph a plan reads.
pub struct GraphDef {
    pub name: QName,
    pub id: u64,
    pub graph: Arc<PropertyGraph>,
    /// Vertex tables first, then edge tables (decision 243).
    pub tables: Vec<ElemTable>,
}

impl GraphDef {
    fn new(pg: &crossdb_opt::PlanGraph, tables: &dyn Tables) -> Result<GraphDef> {
        let (name, id, graph) = (pg.name.clone(), pg.id, pg.graph.clone());
        let mut out = Vec::new();
        let vertex_pos = |alias: &Ident| {
            graph
                .vertices
                .iter()
                .position(|v| v.alias.matches(alias))
                .map(|p| p as u32)
        };
        for (i, (edge, et)) in graph
            .vertices
            .iter()
            .map(|v| (false, v))
            .chain(graph.edges.iter().map(|e| (true, e)))
            .enumerate()
        {
            let q = table_qname(et);
            let source = tables.source(&q).ok_or_else(|| {
                ExecError::internal(format!("the graph's table {} has no source", q.0.join(".")))
            })?;
            let types = source.types();
            let key_cols = et
                .key
                .iter()
                .map(|c| KeyColumn {
                    ty: types[*c].clone(),
                    descending: false,
                    nulls_last: false,
                    collation: None,
                })
                .collect();
            let ends = match &et.endpoints {
                Some((s, d)) => Some((
                    vertex_pos(&s.vertex).ok_or_else(|| {
                        ExecError::internal("an edge table's source names no vertex table")
                    })?,
                    vertex_pos(&d.vertex).ok_or_else(|| {
                        ExecError::internal("an edge table's destination names no vertex table")
                    })?,
                )),
                None => None,
            };
            out.push(ElemTable {
                def: et.clone(),
                source,
                types,
                key_cols,
                edge,
                columns: pg.columns.get(i).cloned().unwrap_or_default(),
                ends,
            });
        }
        Ok(GraphDef {
            name,
            id,
            graph,
            tables: out,
        })
    }

    /// The element tables of nodes (`edge` false) or edges whose labels match `labels`.
    pub fn matching(&self, labels: Option<&LabelExpr>, edge: bool) -> Vec<u32> {
        self.tables
            .iter()
            .enumerate()
            .filter(|(_, t)| t.edge == edge && labels.is_none_or(|l| label_matches(&t.def, l)))
            .map(|(i, _)| i as u32)
            .collect()
    }

    pub fn table(&self, t: u32) -> &ElemTable {
        &self.tables[t as usize]
    }
}

/// Whether an element table's labels satisfy a label expression (as the planner reads it).
pub fn label_matches(et: &ElementTable, l: &LabelExpr) -> bool {
    match l {
        LabelExpr::Name(n) => et.has_label(&Ident::new(n.clone())),
        LabelExpr::Wildcard => !et.labels.is_empty(),
        LabelExpr::Not(x) => !label_matches(et, x),
        LabelExpr::And(xs) => xs.iter().all(|x| label_matches(et, x)),
        LabelExpr::Or(xs) => xs.iter().any(|x| label_matches(et, x)),
    }
}

/// The graphs a plan reads, and the rows of the elements a statement has met.
pub struct PlanGraphs {
    graphs: Vec<GraphDef>,
    /// Rows already read, by element: what a property read uses before it reads the table.
    cache: Mutex<HashMap<GraphElement, Arc<Row>>>,
    /// The graph store the caller gave, for elements of no graph here.
    fallback: Arc<dyn GraphInfo>,
}

impl PlanGraphs {
    pub fn new(
        plan: &Plan,
        tables: &dyn Tables,
        fallback: Arc<dyn GraphInfo>,
    ) -> Result<PlanGraphs> {
        let mut graphs = Vec::new();
        for g in plan.graphs() {
            graphs.push(GraphDef::new(g, tables)?);
        }
        Ok(PlanGraphs {
            graphs,
            cache: Mutex::new(HashMap::new()),
            fallback,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.graphs.is_empty()
    }

    /// The graph `name` the plan reads.
    pub fn graph(&self, name: &QName) -> Result<&GraphDef> {
        self.graphs.iter().find(|g| &g.name == name).ok_or_else(|| {
            ExecError::internal(format!("the plan has no graph {}", name.0.join(".")))
        })
    }

    fn by_id(&self, id: u64) -> Option<&GraphDef> {
        self.graphs.iter().find(|g| g.id == id)
    }

    /// Element `e`'s whole row, read once.
    pub fn row(&self, g: &GraphDef, e: ElemRef) -> Result<Option<Arc<Row>>> {
        let t = g.table(e.table);
        let cols: Vec<usize> = (0..t.types.len()).collect();
        let mut rows = Vec::new();
        for b in t.source.rows(&[e.row], &cols)? {
            rows.extend(b.rows()?);
        }
        Ok(rows.pop().map(Arc::new))
    }

    /// The value naming element `e`, and its row; `None` when the row is gone.
    pub fn element(&self, g: &GraphDef, e: ElemRef) -> Result<Option<(GraphElement, Arc<Row>)>> {
        let Some(row) = self.row(g, e)? else {
            return Ok(None);
        };
        let t = g.table(e.table);
        let vals: Vec<Option<Value>> = t.def.key.iter().map(|c| row[*c].clone()).collect();
        let key =
            key::encode(&t.key_cols, &vals).map_err(|x| ExecError::internal(x.to_string()))?;
        let ge = GraphElement {
            graph: g.id,
            label: e.table,
            key,
        };
        self.cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(ge.clone(), row.clone());
        Ok(Some((ge, row)))
    }

    /// The row an element value names: its element table and row id, and its values.
    pub fn resolve(&self, ge: &GraphElement) -> Result<Option<(&GraphDef, ElemRef, Arc<Row>)>> {
        let Some(g) = self.by_id(ge.graph) else {
            return Ok(None);
        };
        let Some(t) = g.tables.get(ge.label as usize) else {
            return Ok(None);
        };
        let vals =
            key::decode(&t.key_cols, &ge.key).map_err(|x| ExecError::internal(x.to_string()))?;
        let mut cols: Vec<usize> = (0..t.types.len()).collect();
        cols.push(ROWID);
        let read = IndexRead {
            columns: t.def.key.clone(),
            index: Vec::new(),
            equal: vals.clone(),
            range: None,
            name: None,
            seeks: Vec::new(),
        };
        for b in t.source.read(&read, &cols)? {
            for mut r in b.rows()? {
                let id = match r.pop() {
                    Some(Some(Value::Int64(id))) => id,
                    _ => return Err(ExecError::internal("a read gave no row id")),
                };
                // A source may return a superset: keep the row whose key is exactly this one.
                if t.def.key.iter().zip(&vals).all(|(c, v)| &r[*c] == v) {
                    let row = Arc::new(r);
                    self.cache
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(ge.clone(), row.clone());
                    return Ok(Some((
                        g,
                        ElemRef {
                            table: ge.label,
                            row: id,
                        },
                        row,
                    )));
                }
            }
        }
        Ok(None)
    }

    fn cached(&self, ge: &GraphElement) -> Option<Arc<Row>> {
        self.cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(ge)
            .cloned()
    }

    /// The node at one end of edge `e` (`AdjDir::Out` for its source, `In` for its destination).
    pub fn endpoint(&self, g: &GraphDef, e: ElemRef, end: AdjDir) -> Result<Option<ElemRef>> {
        let t = g.table(e.table);
        let (Some((s, d)), Some((src, dst))) = (t.ends, &t.def.endpoints) else {
            return Ok(None);
        };
        let Some(row) = self.row(g, e)? else {
            return Ok(None);
        };
        let (vt, ep) = match end {
            AdjDir::Out => (s, src),
            AdjDir::In => (d, dst),
        };
        let vals: Vec<Option<Value>> = ep.columns.iter().map(|c| row[*c].clone()).collect();
        Ok(self
            .rows_where(g, vt, &ep.referenced, &vals)?
            .into_iter()
            .next()
            .map(|r| ElemRef { table: vt, row: r }))
    }

    /// The row ids of element table `t` whose values on `cols` are `vals` (none when one is NULL).
    pub fn rows_where(
        &self,
        g: &GraphDef,
        t: u32,
        cols: &[usize],
        vals: &[Option<Value>],
    ) -> Result<Vec<RowId>> {
        if vals.iter().any(Option::is_none) {
            return Ok(Vec::new());
        }
        let et = g.table(t);
        let mut read_cols = cols.to_vec();
        read_cols.push(ROWID);
        let read = IndexRead {
            columns: cols.to_vec(),
            index: Vec::new(),
            equal: vals.to_vec(),
            range: None,
            name: None,
            seeks: Vec::new(),
        };
        let mut out = Vec::new();
        for b in et.source.read(&read, &read_cols)? {
            for mut r in b.rows()? {
                let id = match r.pop() {
                    Some(Some(Value::Int64(id))) => id,
                    _ => return Err(ExecError::internal("a read gave no row id")),
                };
                if r.as_slice() == vals {
                    out.push(id);
                }
            }
        }
        Ok(out)
    }

    /// The edges of edge table `et` that leave (`Out`) or reach (`In`) node `node`, as (other node, edge), in that
    /// order: through the adjacency index, or by reading the endpoint columns when the table has none.
    pub fn neighbours(
        &self,
        g: &GraphDef,
        et: u32,
        dir: AdjDir,
        node: ElemRef,
    ) -> Result<Vec<(ElemRef, ElemRef)>> {
        let t = g.table(et);
        let (Some((s, d)), Some((src, dst))) = (t.ends, &t.def.endpoints) else {
            return Ok(Vec::new());
        };
        let (from_t, to_t, from, to) = match dir {
            AdjDir::Out => (s, d, src, dst),
            AdjDir::In => (d, s, dst, src),
        };
        if node.table != from_t {
            return Ok(Vec::new());
        }
        if let Some(list) = t.source.adjacency(dir, node.row)? {
            return Ok(list
                .into_iter()
                .map(|(o, e)| {
                    (
                        ElemRef {
                            table: to_t,
                            row: o,
                        },
                        ElemRef { table: et, row: e },
                    )
                })
                .collect());
        }
        let Some(nrow) = self.row(g, node)? else {
            return Ok(Vec::new());
        };
        let vals: Vec<Option<Value>> = from.referenced.iter().map(|c| nrow[*c].clone()).collect();
        let mut out = Vec::new();
        for e in self.rows_where(g, et, &from.columns, &vals)? {
            let er = ElemRef { table: et, row: e };
            let Some(erow) = self.row(g, er)? else {
                continue;
            };
            let ov: Vec<Option<Value>> = to.columns.iter().map(|c| erow[*c].clone()).collect();
            for o in self.rows_where(g, to_t, &to.referenced, &ov)? {
                out.push((
                    ElemRef {
                        table: to_t,
                        row: o,
                    },
                    er,
                ));
            }
        }
        out.sort_unstable();
        Ok(out)
    }
}

impl PlanGraphs {
    /// The graph and element table position named as the IR prints them.
    fn named_table(&self, graph: &str, table: &str) -> Option<(&GraphDef, usize)> {
        let g = self.graphs.iter().find(|g| g.name.to_string() == graph)?;
        let i = g
            .tables
            .iter()
            .position(|t| table_qname(&t.def).to_string() == table)?;
        Some((g, i))
    }
}

/// An element table's table name, as the IR names it.
fn table_qname(et: &ElementTable) -> QName {
    QName(et.table.parts.iter().map(|p| p.text.clone()).collect())
}

impl GraphInfo for PlanGraphs {
    fn element(&self, graph: &str, table: &str, key: &[Option<Value>]) -> Option<GraphElement> {
        let Some((g, i)) = self.named_table(graph, table) else {
            return self.fallback.element(graph, table, key);
        };
        let t = &g.tables[i];
        let key = key::encode(&t.key_cols, key).ok()?;
        Some(GraphElement {
            graph: g.id,
            label: i as u32,
            key,
        })
    }

    fn element_key(&self, e: &GraphElement, table: &str, column: &str) -> Option<Option<Value>> {
        let Some(g) = self.by_id(e.graph) else {
            return self.fallback.element_key(e, table, column);
        };
        let t = g.tables.get(e.label as usize)?;
        if table_qname(&t.def).to_string() != table {
            return Some(None);
        }
        let c = t.columns.iter().position(|n| n == column)?;
        let k = t.def.key.iter().position(|x| *x == c)?;
        let vals = key::decode(&t.key_cols, &e.key).ok()?;
        Some(vals.into_iter().nth(k).flatten())
    }

    fn labels(&self, e: &GraphElement) -> Vec<String> {
        match self
            .by_id(e.graph)
            .and_then(|g| g.tables.get(e.label as usize))
        {
            Some(t) => t.def.labels.iter().map(|l| l.name.text.clone()).collect(),
            None => self.fallback.labels(e),
        }
    }

    fn property(&self, e: &GraphElement, name: &str) -> Option<Value> {
        let Some(t) = self
            .by_id(e.graph)
            .and_then(|g| g.tables.get(e.label as usize))
        else {
            return self.fallback.property(e, name);
        };
        let col = t.def.property(&Ident::new(name.to_owned()))?.column?;
        let row = match self.cached(e) {
            Some(r) => r,
            None => self.resolve(e).ok().flatten()?.2,
        };
        row.get(col).cloned().flatten()
    }

    fn endpoints(&self, edge: &GraphElement) -> Option<(GraphElement, GraphElement)> {
        let Some(g) = self.by_id(edge.graph) else {
            return self.fallback.endpoints(edge);
        };
        let (_, r, _) = self.resolve(edge).ok().flatten()?;
        let s = self.endpoint(g, r, AdjDir::Out).ok().flatten()?;
        let d = self.endpoint(g, r, AdjDir::In).ok().flatten()?;
        Some((
            self.element(g, s).ok().flatten()?.0,
            self.element(g, d).ok().flatten()?.0,
        ))
    }

    fn is_directed(&self, edge: &GraphElement) -> bool {
        if self.by_id(edge.graph).is_some() {
            true
        } else {
            self.fallback.is_directed(edge)
        }
    }
}
