//! Property graphs over tables (DB 18 decisions 49, 56, 57, 234, 237 and 238): each edge table of a graph gets two
//! adjacency indexes, out (source node → destination node) and in (destination → source), kept in step with every
//! edge write, and nodes that edges still name can't be deleted or re-keyed.
//!
//! **Endpoints.** An edge row names its source and destination nodes by their primary keys: each endpoint is a list
//! of the edge table's columns, one per node primary key column, in key order. An adjacency index stores node UIDs,
//! which a row keeps for life (an update keeps its UID, even when its key changes), so an index entry is
//! (node UID, (other node UID, edge UID)).
//!
//! **Refusals.** An edge whose endpoint holds a NULL is refused with `NotNullViolation` (decision 238), one whose
//! endpoint names no node with `ForeignKeyViolation`, as is deleting a node, or changing its primary key, while an
//! edge names it (decision 237). Each check runs before anything changes, so a refused write changes nothing.
//!
//! **Rebuilds.** [`Graph::create`] packs the edges the edge table already holds into CSR pages. Later writes go to
//! the delta; the scheduler rebuilds the regions whose delta has grown ([`crate::Scheduler::add_adjacency`],
//! decision 239).

use std::sync::Arc;

use crossdb_access::{
    Adjacency, Direction as ScanDirection, ObjectDirectory, ObjectKind, Pages, PagesMut, Quiet,
    QuietMut, Rebuilt,
};
use crossdb_diag::Telemetry;
use crossdb_diag::metrics::Counter;
use crossdb_page::csr::{Direction, Neighbour};
use crossdb_txn::WriteTxn;
use crossdb_types::value::Value;

use crate::error::TableError;
use crate::table::{Row, Table, TableStore};

/// One end of an edge table: the node table, and the edge table's columns that hold the node's primary key, in
/// primary key order.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub node: Table,
    pub columns: Vec<usize>,
}

/// An edge table of a graph and its two endpoints.
#[derive(Debug, Clone)]
pub struct EdgeSpec {
    pub edge: Table,
    pub source: Endpoint,
    pub destination: Endpoint,
}

/// The object IDs of an edge table's two adjacency indexes: each one's directory, then its delta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdjacencyIds {
    pub out_directory: u64,
    pub out_delta: u64,
    pub in_directory: u64,
    pub in_delta: u64,
}

impl AdjacencyIds {
    fn all(&self) -> [u64; 4] {
        [
            self.out_directory,
            self.out_delta,
            self.in_directory,
            self.in_delta,
        ]
    }
}

/// An edge table with its adjacency indexes.
#[derive(Debug, Clone)]
pub struct GraphEdge {
    spec: EdgeSpec,
    out: Adjacency,
    inn: Adjacency,
    ids: AdjacencyIds,
}

impl GraphEdge {
    pub fn spec(&self) -> &EdgeSpec {
        &self.spec
    }

    /// The adjacency index in `direction`.
    pub fn adjacency(&self, direction: Direction) -> Adjacency {
        match direction {
            Direction::Out => self.out,
            Direction::In => self.inn,
        }
    }

    pub fn ids(&self) -> AdjacencyIds {
        self.ids
    }
}

struct Metrics {
    expands: Arc<Counter>,
    neighbours: Arc<Counter>,
    edge_writes: Arc<Counter>,
}

/// A property graph's edge tables and their adjacency indexes.
#[derive(Clone)]
pub struct Graph {
    edges: Vec<GraphEdge>,
    metrics: Option<Arc<Metrics>>,
}

impl std::fmt::Debug for Graph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Graph").field("edges", &self.edges).finish()
    }
}

/// The edge table's identity in its CSR pages' headers (`page-csr/1` keeps it in 4 bytes).
fn edge_table_id(t: &Table) -> Result<u32, TableError> {
    u32::try_from(t.id()).map_err(|_| {
        TableError::definition(format!(
            "edge table object {} does not fit an adjacency index",
            t.id()
        ))
    })
}

fn check_endpoint(edge: &Table, e: &Endpoint, which: &str) -> Result<(), TableError> {
    let pk = &e.node.def().primary_key;
    if e.columns.len() != pk.len() {
        return Err(TableError::definition(format!(
            "the {which} endpoint has {} columns and its node's primary key {}",
            e.columns.len(),
            pk.len()
        )));
    }
    let cols = &edge.def().columns;
    for (&c, part) in e.columns.iter().zip(pk) {
        let Some(col) = cols.get(c) else {
            return Err(TableError::definition(format!(
                "the {which} endpoint names column {c}, which the edge table lacks"
            )));
        };
        let want = &e.node.def().columns[part.column].ty;
        if &col.ty != want {
            return Err(TableError::definition(format!(
                "the {which} endpoint's column {:?} has type {:?}, and its node's key column {:?}",
                col.name, col.ty, want
            )));
        }
    }
    Ok(())
}

impl Graph {
    /// Creates the adjacency indexes of every edge table, of size class `class` (12 to 16), and packs the edges the
    /// tables hold into CSR pages, in the writer's transaction (decision 234). Refused, changing nothing the
    /// transaction keeps, when an endpoint does not match its node's primary key, or an edge holds a NULL endpoint
    /// or names a missing node.
    pub fn create(
        w: &mut WriteTxn<'_>,
        edges: Vec<EdgeSpec>,
        class: u8,
    ) -> Result<Graph, TableError> {
        let mut made = Vec::with_capacity(edges.len());
        for spec in edges {
            check_endpoint(&spec.edge, &spec.source, "source")?;
            check_endpoint(&spec.edge, &spec.destination, "destination")?;
            let table = edge_table_id(&spec.edge)?;
            // Resolve every existing edge before the first change.
            let links = {
                let pages = w.pages();
                let p = Quiet(&pages);
                let mut links = Vec::new();
                for row in spec.edge.scan(
                    &p,
                    std::ops::Bound::Unbounded,
                    std::ops::Bound::Unbounded,
                    ScanDirection::Forward,
                )? {
                    let row = row?;
                    links.push(resolve(&p, &spec, &row.values)?.with(row.uid));
                }
                links
            };
            let mut pages = w.pages();
            let mut p = QuietMut(&mut pages);
            let (out, out_directory, out_delta) =
                Adjacency::create(&mut p, class, table, Direction::Out)?;
            let (inn, in_directory, in_delta) =
                Adjacency::create(&mut p, class, table, Direction::In)?;
            for l in &links {
                link(&mut p, out, inn, l)?;
            }
            out.rebuild(&mut p)?;
            inn.rebuild(&mut p)?;
            made.push(GraphEdge {
                spec,
                out,
                inn,
                ids: AdjacencyIds {
                    out_directory,
                    out_delta,
                    in_directory,
                    in_delta,
                },
            });
        }
        Ok(Graph {
            edges: made,
            metrics: None,
        })
    }

    /// Opens a graph with its edge tables and their adjacency indexes' object IDs. Refused when the object
    /// directory lacks one of them.
    pub fn open<P: Pages>(
        p: &P,
        edges: Vec<(EdgeSpec, AdjacencyIds)>,
    ) -> Result<Graph, TableError> {
        let mut made = Vec::with_capacity(edges.len());
        for (spec, ids) in edges {
            check_endpoint(&spec.edge, &spec.source, "source")?;
            check_endpoint(&spec.edge, &spec.destination, "destination")?;
            let table = edge_table_id(&spec.edge)?;
            let get = |id: u64| {
                ObjectDirectory::get(p, id)?.ok_or_else(|| {
                    TableError::definition(format!("no adjacency object {id} is recorded"))
                })
            };
            let out = Adjacency::open(
                get(ids.out_directory)?,
                get(ids.out_delta)?,
                table,
                Direction::Out,
            )?;
            let inn = Adjacency::open(
                get(ids.in_directory)?,
                get(ids.in_delta)?,
                table,
                Direction::In,
            )?;
            made.push(GraphEdge {
                spec,
                out,
                inn,
                ids,
            });
        }
        Ok(Graph {
            edges: made,
            metrics: None,
        })
    }

    /// The same graph counting its expands and edge writes in the `crossdb.graph.*` metrics (decision 59).
    pub fn with_telemetry(mut self, telemetry: &Telemetry) -> Graph {
        let m = telemetry.metrics();
        self.metrics = Some(Arc::new(Metrics {
            expands: m.counter(
                "crossdb.graph.expands",
                "{expand}",
                "Adjacency lists read: one node's neighbours in one direction.",
            ),
            neighbours: m.counter(
                "crossdb.graph.neighbours",
                "{neighbour}",
                "Neighbours the expands returned, delta merged.",
            ),
            edge_writes: m.counter(
                "crossdb.graph.edge_writes",
                "{edge}",
                "Edges inserted, deleted or moved, each changing both adjacency indexes.",
            ),
        }));
        self
    }

    pub fn edges(&self) -> &[GraphEdge] {
        &self.edges
    }

    /// Edge table `i`.
    pub fn edge(&self, i: usize) -> Result<&GraphEdge, TableError> {
        self.edges
            .get(i)
            .ok_or_else(|| TableError::row(format!("the graph has no edge table {i}")))
    }

    fn count_write(&self) {
        if let Some(m) = &self.metrics {
            m.edge_writes.add(0, 1);
        }
    }

    /// Inserts an edge row into edge table `i` and both its adjacency indexes, and returns its UID. Refused first
    /// when an endpoint is NULL (`NotNullViolation`) or names no node (`ForeignKeyViolation`).
    pub fn insert_edge(
        &self,
        w: &mut WriteTxn<'_>,
        i: usize,
        row: &[Option<Value>],
    ) -> Result<u64, TableError> {
        let e = self.edge(i)?;
        let ends = {
            let pages = w.pages();
            resolve(&Quiet(&pages), &e.spec, row)?
        };
        let uid = e.spec.edge.insert(w, row)?;
        let mut pages = w.pages();
        link(&mut QuietMut(&mut pages), e.out, e.inn, &ends.with(uid))?;
        self.count_write();
        Ok(uid)
    }

    /// Replaces edge `uid`'s values in edge table `i`; when an endpoint changes, the edge moves in both indexes.
    /// `false` (and no change) when there is no such edge.
    pub fn update_edge(
        &self,
        w: &mut WriteTxn<'_>,
        i: usize,
        uid: u64,
        row: &[Option<Value>],
    ) -> Result<bool, TableError> {
        let e = self.edge(i)?;
        let (old, new) = {
            let pages = w.pages();
            let p = Quiet(&pages);
            let Some(old) = e.spec.edge.get(&p, uid)? else {
                return Ok(false);
            };
            (
                resolve(&p, &e.spec, &old.values)?.with(uid),
                resolve(&p, &e.spec, row)?.with(uid),
            )
        };
        if !e.spec.edge.update(w, uid, row)? {
            return Ok(false);
        }
        if old != new {
            let mut pages = w.pages();
            let mut p = QuietMut(&mut pages);
            unlink(&mut p, e.out, e.inn, &old)?;
            link(&mut p, e.out, e.inn, &new)?;
            self.count_write();
        }
        Ok(true)
    }

    /// Deletes edge `uid` from edge table `i` and both its adjacency indexes; `false` when there is no such edge.
    pub fn delete_edge(
        &self,
        w: &mut WriteTxn<'_>,
        i: usize,
        uid: u64,
    ) -> Result<bool, TableError> {
        let e = self.edge(i)?;
        let ends = {
            let pages = w.pages();
            let p = Quiet(&pages);
            match e.spec.edge.get(&p, uid)? {
                Some(old) => resolve(&p, &e.spec, &old.values)?.with(uid),
                None => return Ok(false),
            }
        };
        if !e.spec.edge.delete(w, uid)? {
            return Ok(false);
        }
        let mut pages = w.pages();
        unlink(&mut QuietMut(&mut pages), e.out, e.inn, &ends)?;
        self.count_write();
        Ok(true)
    }

    /// Whether an edge of any edge table names node `uid` of `node`.
    fn named<P: Pages>(&self, p: &P, node: &Table, uid: u64) -> Result<Option<String>, TableError> {
        for e in &self.edges {
            if e.spec.source.node.id() == node.id() && !e.out.neighbours(p, uid)?.is_empty() {
                return Ok(Some(format!(
                    "node {uid} is the source of edges in edge table {}",
                    e.spec.edge.id()
                )));
            }
            if e.spec.destination.node.id() == node.id() && !e.inn.neighbours(p, uid)?.is_empty() {
                return Ok(Some(format!(
                    "node {uid} is the destination of edges in edge table {}",
                    e.spec.edge.id()
                )));
            }
        }
        Ok(None)
    }

    /// Deletes node `uid` of `node`; `false` when there is no such row. Refused with `ForeignKeyViolation` while an
    /// edge names it (decision 237).
    pub fn delete_node(
        &self,
        w: &mut WriteTxn<'_>,
        node: &Table,
        uid: u64,
    ) -> Result<bool, TableError> {
        {
            let pages = w.pages();
            if let Some(what) = self.named(&Quiet(&pages), node, uid)? {
                return Err(TableError::ForeignKey {
                    what: format!("{what}, so it can't be deleted"),
                });
            }
        }
        node.delete(w, uid)
    }

    /// Replaces node `uid`'s values; `false` when there is no such row. A change to its primary key is refused with
    /// `ForeignKeyViolation` while an edge names it (decision 237); its other columns change freely.
    pub fn update_node(
        &self,
        w: &mut WriteTxn<'_>,
        node: &Table,
        uid: u64,
        row: &[Option<Value>],
    ) -> Result<bool, TableError> {
        {
            let pages = w.pages();
            let p = Quiet(&pages);
            let Some(old) = node.get(&p, uid)? else {
                return Ok(false);
            };
            let rekeyed = node
                .def()
                .primary_key
                .iter()
                .any(|k| old.values.get(k.column) != row.get(k.column));
            if rekeyed && let Some(what) = self.named(&p, node, uid)? {
                return Err(TableError::ForeignKey {
                    what: format!("{what}, so its primary key can't change"),
                });
            }
        }
        node.update(w, uid, row)
    }

    /// Node `uid`'s neighbours through edge table `i` in `direction`, as (other node UID, edge UID) in that order,
    /// delta merged, as `p` sees them.
    pub fn expand<P: Pages>(
        &self,
        p: &P,
        i: usize,
        direction: Direction,
        uid: u64,
    ) -> Result<Vec<Neighbour>, TableError> {
        let n = self.edge(i)?.adjacency(direction).neighbours(p, uid)?;
        if let Some(m) = &self.metrics {
            m.expands.add(0, 1);
            m.neighbours.add(0, n.len() as u64);
        }
        Ok(n)
    }

    /// Node `uid`'s neighbour rows through edge table `i` in `direction`: each edge row with the node at its other
    /// end.
    pub fn expand_rows<P: Pages>(
        &self,
        p: &P,
        i: usize,
        direction: Direction,
        uid: u64,
    ) -> Result<Vec<(Row, Row)>, TableError> {
        let e = self.edge(i)?;
        let other = match direction {
            Direction::Out => &e.spec.destination.node,
            Direction::In => &e.spec.source.node,
        };
        let mut out = Vec::new();
        for n in self.expand(p, i, direction, uid)? {
            let edge = e.spec.edge.get(p, n.edge)?;
            let node = other.get(p, n.target)?;
            match (edge, node) {
                (Some(edge), Some(node)) => out.push((edge, node)),
                _ => {
                    return Err(TableError::row(format!(
                        "adjacency index of edge table {} names edge {} to node {}, which is missing",
                        e.spec.edge.id(),
                        n.edge,
                        n.target
                    )));
                }
            }
        }
        Ok(out)
    }

    /// Rebuilds both adjacency indexes of edge table `i` whole, in the writer's transaction.
    pub fn rebuild(&self, w: &mut WriteTxn<'_>, i: usize) -> Result<[Rebuilt; 2], TableError> {
        let e = self.edge(i)?;
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        Ok([e.out.rebuild(&mut p)?, e.inn.rebuild(&mut p)?])
    }

    /// Drops every adjacency index (DROP PROPERTY GRAPH, decision 234): frees their pages and removes their objects,
    /// in the writer's transaction. The node and edge tables stay. Returns the pages freed.
    pub fn drop(self, w: &mut WriteTxn<'_>) -> Result<u64, TableError> {
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let mut freed = 0;
        for e in &self.edges {
            freed += e.out.free_pages(&mut p)? + e.inn.free_pages(&mut p)?;
            for id in e.ids.all() {
                let gone = ObjectDirectory::remove(&mut p, id)?;
                debug_assert!(gone.is_some_and(|o| matches!(
                    o.kind,
                    ObjectKind::AdjacencyDirectory | ObjectKind::AdjacencyDelta
                )));
            }
        }
        Ok(freed)
    }
}

/// An edge's two node UIDs, and with [`Ends::with`] its own UID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ends {
    source: u64,
    destination: u64,
    edge: u64,
}

impl Ends {
    fn with(mut self, edge: u64) -> Ends {
        self.edge = edge;
        self
    }
}

/// The node UIDs an edge row names: refused on a NULL endpoint or a missing node.
fn resolve<P: Pages>(p: &P, spec: &EdgeSpec, row: &[Option<Value>]) -> Result<Ends, TableError> {
    Ok(Ends {
        source: node_of(p, &spec.edge, &spec.source, row, "source")?,
        destination: node_of(p, &spec.edge, &spec.destination, row, "destination")?,
        edge: 0,
    })
}

fn node_of<P: Pages>(
    p: &P,
    edge: &Table,
    e: &Endpoint,
    row: &[Option<Value>],
    which: &str,
) -> Result<u64, TableError> {
    let cols = &edge.def().columns;
    if row.len() != cols.len() {
        return Err(TableError::row(format!(
            "the edge table has {} columns and the row has {} values",
            cols.len(),
            row.len()
        )));
    }
    let mut key = Vec::with_capacity(e.columns.len());
    for &c in &e.columns {
        match &row[c] {
            Some(v) => key.push(Some(v.clone())),
            None => {
                return Err(TableError::NotNull {
                    column: cols[c].name.clone(),
                });
            }
        }
    }
    match e.node.get_by_key(p, &key)? {
        Some(node) => Ok(node.uid),
        None => Err(TableError::ForeignKey {
            what: format!(
                "the edge's {which} names a row of table {} that does not exist",
                e.node.id()
            ),
        }),
    }
}

fn link<W: PagesMut>(
    w: &mut W,
    out: Adjacency,
    inn: Adjacency,
    e: &Ends,
) -> Result<(), TableError> {
    out.insert(
        w,
        e.source,
        Neighbour {
            target: e.destination,
            edge: e.edge,
        },
    )?;
    inn.insert(
        w,
        e.destination,
        Neighbour {
            target: e.source,
            edge: e.edge,
        },
    )?;
    Ok(())
}

fn unlink<W: PagesMut>(
    w: &mut W,
    out: Adjacency,
    inn: Adjacency,
    e: &Ends,
) -> Result<(), TableError> {
    let a = out.delete(
        w,
        e.source,
        Neighbour {
            target: e.destination,
            edge: e.edge,
        },
    )?;
    let b = inn.delete(
        w,
        e.destination,
        Neighbour {
            target: e.source,
            edge: e.edge,
        },
    )?;
    if !(a && b) {
        return Err(TableError::row(format!(
            "edge {} was missing from an adjacency index",
            e.edge
        )));
    }
    Ok(())
}
