//! Result batches: CrossDB's columnar format, read in place (wiki CrossDB-C-ABI, "Result batches").
//!
//! [`build`] turns rows of values into a [`BatchData`]: one column per result column, each with a validity bitmask,
//! 64-byte aligned data, end offsets for variable-width values, an index into the batch's node or edge table for
//! `NODE` and `EDGE`, and value handles for values above `CROSSDB_INLINE_LIMIT`. The `crossdb_batch_header` and
//! its columns point into buffers the batch owns, so a caller reads them with no copy until it releases the batch.
//! Released data buffers go back to the connection's [`Pool`].

use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, Weak};

use crossdb_sys::AlignedBuf;
use crossdb_types::record::{decode_value, encode_value};
use crossdb_types::ty::Type;
use crossdb_types::value::{GraphElement, Value};

use crate::abi::{
    CROSSDB_BATCH_ROWS, CROSSDB_INLINE_LIMIT, CROSSDB_LAYOUT_ELEMENT, CROSSDB_LAYOUT_FIXED,
    CROSSDB_LAYOUT_HANDLE, CROSSDB_LAYOUT_VARIABLE, crossdb_batch_header, crossdb_column,
    crossdb_element, crossdb_str,
};
use crate::error::Failure;
use crate::metrics::{Kind, METRICS};

/// Data buffers are aligned to 64 bytes, a cache line, for vectorised readers.
pub const DATA_ALIGN: usize = 64;
/// The most buffers a pool keeps.
const POOL_CAPACITY: usize = 64;

/// A result column: its name, type and model metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnSpec {
    pub name: String,
    pub ty: Type,
    /// `NODE`, `EDGE` and `PATH`: the graph's name.
    pub graph: Option<String>,
    /// `NODE`, `EDGE` and `PATH`: the pattern's labels.
    pub labels: Vec<String>,
}

impl ColumnSpec {
    pub fn new(name: impl Into<String>, ty: Type) -> ColumnSpec {
        ColumnSpec {
            name: name.into(),
            ty,
            graph: None,
            labels: Vec::new(),
        }
    }

    pub fn graph(mut self, graph: &str, labels: &[&str]) -> ColumnSpec {
        self.graph = Some(graph.to_string());
        self.labels = labels.iter().map(|l| l.to_string()).collect();
        self
    }
}

/// A connection's pool of released data buffers.
#[derive(Default)]
pub struct Pool {
    buffers: Mutex<Vec<AlignedBuf>>,
}

impl Pool {
    /// A zeroed buffer of at least `len` bytes (`len` > 0): a pooled one if one is large enough.
    fn take(&self, len: usize) -> AlignedBuf {
        let mut buffers = self.buffers.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(i) = buffers.iter().position(|b| b.len() >= len) {
            let mut b = buffers.swap_remove(i);
            b[..len].fill(0);
            return b;
        }
        drop(buffers);
        AlignedBuf::zeroed(len, DATA_ALIGN).expect("a non-zero length and a power-of-two alignment")
    }

    fn give(&self, buffer: AlignedBuf) {
        let mut buffers = self.buffers.lock().unwrap_or_else(|p| p.into_inner());
        if buffers.len() < POOL_CAPACITY {
            buffers.push(buffer);
        }
    }

    /// How many buffers the pool holds.
    pub fn len(&self) -> usize {
        self.buffers.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// How a column's values are read back for `crossdb_value_text`.
enum Source {
    /// Fixed-width slots of `width` bytes.
    Fixed(usize),
    /// Bytes between end offsets.
    Variable,
    /// A `u32` index into the node (false) or edge (true) table.
    Element(bool),
    /// A `u64` value handle (index + 1 into `large`; 0 for NULL).
    Handle,
}

struct OwnedColumn {
    name: String,
    descriptor: Vec<u8>,
    validity: Vec<u64>,
    data: Option<AlignedBuf>,
    data_len: usize,
    offsets: Vec<u64>,
    graph: String,
    label_text: Vec<String>,
    labels: Vec<crossdb_str>,
    ty: Type,
    source: Source,
}

/// One result batch: the header and columns the caller reads, and the buffers they point into.
pub struct BatchData {
    header: crossdb_batch_header,
    columns: Vec<crossdb_column>,
    owned: Vec<OwnedColumn>,
    nodes: Vec<crossdb_element>,
    edges: Vec<crossdb_element>,
    /// Each node's and edge's `row-record/1` value bytes, to read them back as values.
    node_bytes: Vec<Vec<u8>>,
    edge_bytes: Vec<Vec<u8>>,
    /// Values above the inline limit, fetched by handle.
    large: Vec<Vec<u8>>,
    bytes: usize,
    pool: Option<Weak<Pool>>,
}

// SAFETY: every raw pointer in `header`, `columns`, `nodes`, `edges` and the columns' `labels` points into a heap
// buffer this batch owns (`owned`, `node_bytes`, `edge_bytes`, or its own vectors). The buffers are written only by
// `build`, before the batch is shared, and never change or move afterwards, so the batch may move to another thread
// (Send) and be read from several at once (Sync), as the ABI allows.
unsafe impl Send for BatchData {}
// SAFETY: as for Send above: after `build`, nothing writes through any of the pointers.
unsafe impl Sync for BatchData {}

impl BatchData {
    /// The header; its pointers are valid while the batch lives.
    pub fn header(&self) -> &crossdb_batch_header {
        &self.header
    }

    pub fn rows(&self) -> u64 {
        self.header.row_count
    }

    pub fn column_count(&self) -> usize {
        self.owned.len()
    }

    /// The bytes of the value behind handle `handle`.
    pub fn fetch(&self, handle: u64) -> Option<&[u8]> {
        let i = usize::try_from(handle).ok()?.checked_sub(1)?;
        self.large.get(i).map(Vec::as_slice)
    }

    /// Whether row `row` of column `column` holds a value.
    fn valid(&self, column: usize, row: usize) -> bool {
        self.owned[column].validity[row / 64] >> (row % 64) & 1 == 1
    }

    /// The value at `column`, `row`: `Ok(None)` for NULL, `Err` when either is out of range.
    pub fn value(&self, column: u32, row: u64) -> Result<Option<Value>, Failure> {
        let c = column as usize;
        if c >= self.owned.len() {
            return Err(Failure::invalid(format!(
                "column {column} is past the batch's {} columns",
                self.owned.len()
            )));
        }
        if row >= self.rows() {
            return Err(Failure::invalid(format!(
                "row {row} is past the batch's {} rows",
                self.rows()
            )));
        }
        let r = row as usize;
        if !self.valid(c, r) {
            return Ok(None);
        }
        let col = &self.owned[c];
        let data: &[u8] = col.data.as_ref().map_or(&[], |d| &d[..col.data_len]);
        let bytes: &[u8] = match col.source {
            Source::Fixed(w) => &data[r * w..(r + 1) * w],
            Source::Variable => {
                let start = if r == 0 {
                    0
                } else {
                    col.offsets[r - 1] as usize
                };
                &data[start..col.offsets[r] as usize]
            }
            Source::Element(edge) => {
                let i = u32::from_le_bytes(data[r * 4..r * 4 + 4].try_into().expect("4 bytes"))
                    as usize;
                if edge {
                    &self.edge_bytes[i]
                } else {
                    &self.node_bytes[i]
                }
            }
            Source::Handle => {
                let h = u64::from_le_bytes(data[r * 8..r * 8 + 8].try_into().expect("8 bytes"));
                self.fetch(h)
                    .expect("a valid row's handle names a large value")
            }
        };
        decode_value(&col.ty, bytes).map(Some).map_err(|e| {
            Failure::new(
                crate::abi::CROSSDB_ERROR,
                crossdb_diag::Code::InternalError,
                format!("a batch value does not decode: {e}"),
            )
        })
    }

    /// The canonical text of the value at `column`, `row`; empty for NULL.
    pub fn text(&self, column: u32, row: u64) -> Result<String, Failure> {
        Ok(self
            .value(column, row)?
            .map(|v| v.to_text())
            .unwrap_or_default())
    }

    /// The batch's bytes, for `ffi.batches.outstanding_bytes`.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for BatchData {
    fn drop(&mut self) {
        METRICS.batches_outstanding.fetch_sub(1, Relaxed);
        METRICS
            .batches_outstanding_bytes
            .fetch_sub(self.bytes as i64, Relaxed);
        if let Some(pool) = self.pool.as_ref().and_then(Weak::upgrade) {
            for c in &mut self.owned {
                if let Some(b) = c.data.take() {
                    pool.give(b);
                }
            }
        }
    }
}

/// Interns graph elements into a node or edge table.
#[derive(Default)]
struct Elements {
    index: HashMap<GraphElement, u32>,
    table: Vec<GraphElement>,
    bytes: Vec<Vec<u8>>,
}

impl Elements {
    fn add(&mut self, ty: &Type, g: &GraphElement, v: &Value) -> Result<u32, Failure> {
        if let Some(&i) = self.index.get(g) {
            return Ok(i);
        }
        let i = self.table.len() as u32;
        self.bytes.push(
            encode_value(ty, v)
                .map_err(|e| Failure::refused(format!("a graph element does not encode: {e}")))?,
        );
        self.table.push(g.clone());
        self.index.insert(g.clone(), i);
        Ok(i)
    }

    fn c_table(&self) -> Vec<crossdb_element> {
        self.table
            .iter()
            .map(|g| crossdb_element {
                graph: g.graph,
                label: g.label,
                reserved: 0,
                key: g.key.as_ptr(),
                key_len: g.key.len() as u64,
            })
            .collect()
    }
}

/// Builds one batch of at most `CROSSDB_BATCH_ROWS` rows. Each row has one value per column, `None` for NULL.
pub fn build(
    specs: &[ColumnSpec],
    rows: &[Vec<Option<Value>>],
    pool: Option<&Arc<Pool>>,
) -> Result<BatchData, Failure> {
    if rows.len() > CROSSDB_BATCH_ROWS as usize {
        return Err(Failure::new(
            crate::abi::CROSSDB_ERROR,
            crossdb_diag::Code::InternalError,
            "a batch holds at most 4096 rows",
        ));
    }
    let n = rows.len();
    let fresh = |len: usize| -> Option<AlignedBuf> {
        (len > 0).then(|| match pool {
            Some(p) => p.take(len),
            None => AlignedBuf::zeroed(len, DATA_ALIGN)
                .expect("a non-zero length and a power-of-two alignment"),
        })
    };
    let mut nodes = Elements::default();
    let mut edges = Elements::default();
    let mut large: Vec<Vec<u8>> = Vec::new();
    let mut owned = Vec::with_capacity(specs.len());
    for (ci, spec) in specs.iter().enumerate() {
        let mut validity = vec![0u64; n.div_ceil(64)];
        let cell = |r: usize| -> Result<Option<&Value>, Failure> {
            let row = &rows[r];
            if row.len() != specs.len() {
                return Err(Failure::new(
                    crate::abi::CROSSDB_ERROR,
                    crossdb_diag::Code::InternalError,
                    "a row has the wrong number of values",
                ));
            }
            Ok(row[ci].as_ref())
        };
        for r in 0..n {
            if cell(r)?.is_some() {
                validity[r / 64] |= 1 << (r % 64);
            }
        }
        let (source, data, data_len, offsets) = match (&spec.ty, spec.ty.fixed_width()) {
            (_, Some(w)) => {
                let mut data = fresh(w * n);
                for r in 0..n {
                    if let (Some(v), Some(d)) = (cell(r)?, data.as_mut()) {
                        let b = encode_value(&spec.ty, v)
                            .map_err(|e| Failure::refused(format!("column {}: {e}", spec.name)))?;
                        d[r * w..(r + 1) * w].copy_from_slice(&b);
                    }
                }
                (Source::Fixed(w), data, w * n, Vec::new())
            }
            (Type::Node | Type::Edge, None) => {
                let edge = spec.ty == Type::Edge;
                let mut data = fresh(4 * n);
                for r in 0..n {
                    if let (Some(v), Some(d)) = (cell(r)?, data.as_mut()) {
                        let g = match v {
                            Value::Node(g) | Value::Edge(g) => g,
                            other => {
                                return Err(Failure::refused(format!(
                                    "column {}: a {} value is not a {}",
                                    spec.name,
                                    other.kind(),
                                    spec.ty
                                )));
                            }
                        };
                        let table = if edge { &mut edges } else { &mut nodes };
                        let i = table.add(&spec.ty, g, v)?;
                        d[r * 4..r * 4 + 4].copy_from_slice(&i.to_le_bytes());
                    }
                }
                (Source::Element(edge), data, 4 * n, Vec::new())
            }
            (_, None) => {
                let mut values = Vec::with_capacity(n);
                for r in 0..n {
                    values.push(match cell(r)? {
                        Some(v) => {
                            Some(encode_value(&spec.ty, v).map_err(|e| {
                                Failure::refused(format!("column {}: {e}", spec.name))
                            })?)
                        }
                        None => None,
                    });
                }
                let by_handle = values
                    .iter()
                    .flatten()
                    .any(|b| b.len() as u64 > CROSSDB_INLINE_LIMIT);
                if by_handle {
                    let mut data = fresh(8 * n);
                    for (r, v) in values.into_iter().enumerate() {
                        if let (Some(b), Some(d)) = (v, data.as_mut()) {
                            large.push(b);
                            d[r * 8..r * 8 + 8]
                                .copy_from_slice(&(large.len() as u64).to_le_bytes());
                        }
                    }
                    (Source::Handle, data, 8 * n, Vec::new())
                } else {
                    let total: usize = values.iter().flatten().map(Vec::len).sum();
                    let mut data = fresh(total);
                    let mut offsets = Vec::with_capacity(n);
                    let mut at = 0usize;
                    for v in values {
                        if let (Some(b), Some(d)) = (v, data.as_mut()) {
                            d[at..at + b.len()].copy_from_slice(&b);
                            at += b.len();
                        }
                        offsets.push(at as u64);
                    }
                    (Source::Variable, data, total, offsets)
                }
            }
        };
        owned.push(OwnedColumn {
            name: spec.name.clone(),
            descriptor: spec.ty.descriptor(),
            validity,
            data,
            data_len,
            offsets,
            graph: spec.graph.clone().unwrap_or_default(),
            label_text: spec.labels.clone(),
            labels: Vec::new(),
            ty: spec.ty.clone(),
            source,
        });
    }
    let mut columns = Vec::with_capacity(owned.len());
    let mut bytes = 0usize;
    for c in &mut owned {
        c.labels = c
            .label_text
            .iter()
            .map(|l| crossdb_str {
                ptr: l.as_ptr(),
                len: l.len() as u64,
            })
            .collect();
        let (layout, width) = match c.source {
            Source::Fixed(w) => (CROSSDB_LAYOUT_FIXED, w as u32),
            Source::Variable => (CROSSDB_LAYOUT_VARIABLE, 0),
            Source::Element(_) => (CROSSDB_LAYOUT_ELEMENT, 4),
            Source::Handle => (CROSSDB_LAYOUT_HANDLE, 8),
        };
        let mut col = crossdb_column::zeroed();
        col.size = size_of::<crossdb_column>() as u32;
        col.type_code = c.ty.code();
        col.layout = layout;
        col.width = width;
        col.name = c.name.as_ptr();
        col.name_len = c.name.len() as u64;
        col.descriptor = c.descriptor.as_ptr();
        col.descriptor_len = c.descriptor.len() as u64;
        if !c.validity.is_empty() {
            col.validity = c.validity.as_ptr();
        }
        if let Some(d) = &c.data {
            col.data = d.as_ptr();
        }
        col.data_len = c.data_len as u64;
        if matches!(c.source, Source::Variable) {
            col.offsets = c.offsets.as_ptr();
        }
        if !c.graph.is_empty() {
            col.graph = c.graph.as_ptr();
            col.graph_len = c.graph.len() as u64;
        }
        if !c.labels.is_empty() {
            col.labels = c.labels.as_ptr();
            col.label_count = c.labels.len() as u32;
        }
        bytes += c.data_len + 8 * c.validity.len() + 8 * c.offsets.len();
        columns.push(col);
    }
    bytes += large.iter().map(Vec::len).sum::<usize>();
    let node_table = nodes.c_table();
    let edge_table = edges.c_table();
    let mut batch = BatchData {
        header: crossdb_batch_header::zeroed(),
        columns,
        owned,
        nodes: node_table,
        edges: edge_table,
        node_bytes: nodes.bytes,
        edge_bytes: edges.bytes,
        large,
        bytes,
        pool: pool.map(Arc::downgrade),
    };
    // The tables' keys point into the interned elements, which `build` drops: point them at the value bytes kept in
    // the batch instead (a node's or edge's key is its value bytes after the 16-byte graph, label and reserved
    // fields).
    for (e, b) in batch
        .nodes
        .iter_mut()
        .zip(&batch.node_bytes)
        .chain(batch.edges.iter_mut().zip(&batch.edge_bytes))
    {
        e.key = b[16..].as_ptr();
        e.key_len = (b.len() - 16) as u64;
    }
    batch.header = crossdb_batch_header {
        size: size_of::<crossdb_batch_header>() as u32,
        column_count: batch.columns.len() as u32,
        row_count: n as u64,
        columns: if batch.columns.is_empty() {
            std::ptr::null()
        } else {
            batch.columns.as_ptr()
        },
        nodes: if batch.nodes.is_empty() {
            std::ptr::null()
        } else {
            batch.nodes.as_ptr()
        },
        node_count: batch.nodes.len() as u64,
        edges: if batch.edges.is_empty() {
            std::ptr::null()
        } else {
            batch.edges.as_ptr()
        },
        edge_count: batch.edges.len() as u64,
    };
    METRICS.batches_outstanding.fetch_add(1, Relaxed);
    METRICS
        .batches_outstanding_bytes
        .fetch_add(batch.bytes as i64, Relaxed);
    Ok(batch)
}

/// A handle on a batch: what `crossdb_batch` points at. Several handles may share one batch (a reply's batch
/// returned twice); each is released on its own.
pub struct BatchHandle {
    pub data: Arc<BatchData>,
}

impl BatchHandle {
    pub fn new(data: Arc<BatchData>) -> BatchHandle {
        METRICS.opened(Kind::Batch);
        BatchHandle { data }
    }
}

impl Drop for BatchHandle {
    fn drop(&mut self) {
        METRICS.closed(Kind::Batch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Option<Value> {
        Some(Value::Text(s.into()))
    }

    #[test]
    fn fixed_and_variable_columns_are_laid_out_as_specified() {
        let specs = [
            ColumnSpec::new("id", Type::Int64),
            ColumnSpec::new("label", Type::Text),
        ];
        let rows = vec![
            vec![Some(Value::Int64(1)), text("a")],
            vec![None, None],
            vec![Some(Value::Int64(3)), text("ccc")],
        ];
        let b = build(&specs, &rows, None).expect("builds");
        let h = b.header();
        assert_eq!((h.column_count, h.row_count), (2, 3));
        let cols = &b.columns;
        assert_eq!(cols[0].layout, CROSSDB_LAYOUT_FIXED);
        assert_eq!(cols[0].width, 8);
        assert_eq!(cols[0].data as usize % DATA_ALIGN, 0);
        assert_eq!(b.owned[0].validity, vec![0b101]);
        assert_eq!(
            &b.owned[0].data.as_ref().expect("data")[..24],
            &[
                1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0
            ]
        );
        assert_eq!(cols[1].layout, CROSSDB_LAYOUT_VARIABLE);
        assert_eq!(b.owned[1].offsets, vec![1, 1, 4]);
        assert_eq!(b.text(1, 2).expect("text"), "ccc");
        assert_eq!(b.text(0, 1).expect("null"), "");
        assert_eq!(b.value(0, 1).expect("null"), None);
        assert!(b.value(2, 0).is_err() && b.value(0, 3).is_err());
    }

    #[test]
    fn nodes_appear_once_in_the_node_table() {
        let g = GraphElement {
            graph: 1,
            label: 2,
            key: vec![9, 9],
        };
        let specs = [ColumnSpec::new("who", Type::Node).graph("demo", &["Person"])];
        let rows = vec![
            vec![Some(Value::Node(g.clone()))],
            vec![Some(Value::Node(g.clone()))],
        ];
        let b = build(&specs, &rows, None).expect("builds");
        assert_eq!(b.header().node_count, 1);
        assert_eq!(b.columns[0].layout, CROSSDB_LAYOUT_ELEMENT);
        assert_eq!(b.columns[0].label_count, 1);
        assert_eq!(b.value(0, 1).expect("node"), Some(Value::Node(g)));
        assert_eq!(b.nodes[0].key_len, 2);
    }

    #[test]
    fn large_values_come_by_handle() {
        let big = vec![7u8; CROSSDB_INLINE_LIMIT as usize + 1];
        let specs = [ColumnSpec::new("blob", Type::Binary)];
        let b = build(&specs, &[vec![Some(Value::Binary(big.clone()))]], None).expect("builds");
        assert_eq!(b.columns[0].layout, CROSSDB_LAYOUT_HANDLE);
        let h = u64::from_le_bytes(
            b.owned[0].data.as_ref().expect("data")[..8]
                .try_into()
                .expect("8"),
        );
        assert_eq!(b.fetch(h).expect("fetched"), big.as_slice());
        assert!(b.fetch(0).is_none() && b.fetch(99).is_none());
    }

    #[test]
    fn released_buffers_return_to_the_pool() {
        let pool = Arc::new(Pool::default());
        let specs = [ColumnSpec::new("id", Type::Int64)];
        let b = build(&specs, &[vec![Some(Value::Int64(1))]], Some(&pool)).expect("builds");
        assert!(pool.is_empty());
        drop(b);
        assert_eq!(pool.len(), 1);
        let b = build(&specs, &[vec![None]], Some(&pool)).expect("reuses");
        assert!(pool.is_empty());
        assert_eq!(b.value(0, 0).expect("null"), None);
        assert_eq!(
            &b.owned[0].data.as_ref().expect("data")[..8],
            &[0; 8],
            "a reused buffer is zeroed"
        );
    }
}
