//! The plan as `crossdb-plan/4` rows (wiki CrossDB-Plan-Format), and their text form: PostgreSQL's COPY text
//! format, restricted as the wiki page says (decision 27). Versions 1 and 2 have the first twelve columns; version 3
//! (DB 18 decision 282) adds `seeks`, and version 4 (JAM-1057 decision 25bs) the graph step operators.

use std::fmt;

use crossdb_ir::text::NamedExprWriter;
use crossdb_ir::{ExprId, Ir, NodeId, Op};

use crate::plan::{Plan, PlanOp};

/// The format's first line in a golden file of the version epoch 1 writes (DB 42 decision 16; JAM-1057 decision 25bs).
pub const HEADER: &str = "crossdb-plan 4";
/// The first line of a version 3 golden file (DB 18 decision 282).
pub const HEADER_V3: &str = "crossdb-plan 3";
/// The first line of a version 2 golden file.
pub const HEADER_V2: &str = "crossdb-plan 2";
/// The first line of a version 1 golden file.
pub const HEADER_V1: &str = "crossdb-plan 1";

/// The format version epoch 1 writes.
pub const VERSION: u32 = 4;

/// The thirteen columns of versions 3 and 4, in order; versions 1 and 2 have the first twelve.
pub const COLUMNS: [&str; 13] = [
    "node",
    "parent",
    "operator",
    "object",
    "access",
    "index",
    "seek_columns",
    "predicate",
    "scan_check",
    "exemption",
    "estimate_rows",
    "actual_rows",
    "seeks",
];

/// The number of columns of format version `version`.
fn column_count(version: u32) -> usize {
    if version >= 3 { 13 } else { 12 }
}

/// The `access` column's domain.
const ACCESS: [&str; 4] = ["full-scan", "index-seek", "index-range", "index-scan"];
/// The values version 2 added (wiki CrossDB-Plan-Format, "Version 2"): two operators and one access.
const V2_OPERATORS: [&str; 2] = ["MergeJoin", "SortedAggregate"];
const V2_ACCESS: &str = "index-scan";
/// The operators version 4 added (wiki CrossDB-Plan-Format, "Version 4"): the graph steps (decision 25bs).
const V4_OPERATORS: [&str; 3] = ["NodeScan", "Expand", "PathSearch"];
/// The `scan_check` column's domain.
const SCAN_CHECK: [&str; 4] = ["indexed", "not-checked", "exempt", "refused"];

/// One row of `crossdb-plan/4`: one plan node.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PlanRow {
    pub node: i32,
    pub parent: Option<i32>,
    pub operator: String,
    pub object: Option<String>,
    pub access: Option<String>,
    pub index: Option<String>,
    pub seek_columns: Option<String>,
    pub predicate: Option<String>,
    pub scan_check: Option<String>,
    pub exemption: Option<String>,
    /// Reserved for DB 46a; always `None` in versions 1 to 3.
    pub estimate_rows: Option<i64>,
    /// Reserved for DB 46b; always `None` in versions 1 to 3.
    pub actual_rows: Option<i64>,
    /// Since version 3: an inverted index read's stored leaf paths, as CrossQL string literals joined by `, `.
    pub seeks: Option<String>,
}

/// `s` as a CrossQL string literal: in single quotes, each quote doubled.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn qname(q: &crossdb_ir::op::QName) -> String {
    q.0.join(".")
}

/// The object an IR operator names (wiki CrossDB-Plan-Format, "Names").
fn object(op: &Op) -> Option<String> {
    Some(match op {
        Op::Scan { table, .. }
        | Op::Insert { table, .. }
        | Op::Update { table, .. }
        | Op::Delete { table, .. }
        | Op::Merge { table, .. }
        | Op::CreateTable { table, .. }
        | Op::AlterTable { table, .. } => qname(table),
        Op::Match { graph, .. }
        | Op::GraphChange { graph, .. }
        | Op::NodeScan { graph, .. }
        | Op::Expand { graph, .. }
        | Op::PathSearch { graph, .. } => qname(graph),
        Op::DropTable { name, .. }
        | Op::DropIndex { name, .. }
        | Op::DropPropertyGraph { name, .. }
        | Op::DropSchema { name, .. }
        | Op::CreateIndex { name, .. }
        | Op::CreatePropertyGraph { name, .. }
        | Op::AlterPropertyGraph { name, .. }
        | Op::CreateSchema { name, .. } => qname(name),
        _ => return None,
    })
}

/// The conjuncts as one expression: the conjunct alone, or `and(…)` of several.
fn joined(w: &NamedExprWriter, es: &[ExprId]) -> Option<String> {
    match es {
        [] => None,
        [e] => Some(w.expr(*e)),
        _ => Some(format!(
            "and({})",
            es.iter().map(|e| w.expr(*e)).collect::<Vec<_>>().join(", ")
        )),
    }
}

impl Plan {
    /// `EXPLAIN ANALYZE`'s rows (DB 46b): [`Plan::rows`] with `actual_rows` from `actual`, which gives the rows a
    /// plan node produced over all its runs, or `None` when it never ran (decisions 4 and 7).
    pub fn analyzed_rows(
        &self,
        ir: &Ir,
        actual: &dyn Fn(crate::plan::PlanId) -> Option<u64>,
    ) -> Vec<PlanRow> {
        let mut rows = self.rows(ir);
        for (row, id) in rows.iter_mut().zip(self.preorder()) {
            row.actual_rows = actual(id).map(|n| i64::try_from(n).unwrap_or(i64::MAX));
        }
        rows
    }

    /// The plan's rows, in pre-order from the roots (decision 30).
    pub fn rows(&self, ir: &Ir) -> Vec<PlanRow> {
        let w = NamedExprWriter::new(ir);
        let order = self.preorder();
        let mut number = vec![0i32; self.node_count()];
        for (i, id) in order.iter().enumerate() {
            number[id.index()] = i as i32 + 1;
        }
        let mut parent = vec![None; self.node_count()];
        for (id, n) in self.nodes() {
            for i in &n.inputs {
                parent[i.index()] = Some(number[id.index()]);
            }
        }
        let node_pred = |n: NodeId| -> Option<String> {
            match &ir.node(n).op {
                Op::Filter { pred } => Some(w.expr(*pred)),
                Op::Join { on: Some(e), .. } => Some(w.expr(*e)),
                _ => None,
            }
        };
        order
            .iter()
            .map(|id| {
                let n = self.node(*id);
                let mut row = PlanRow {
                    node: number[id.index()],
                    parent: parent[id.index()],
                    ..PlanRow::default()
                };
                match &n.op {
                    PlanOp::Logical(x) => {
                        row.operator = ir.node(*x).op.name().to_owned();
                        row.object = object(&ir.node(*x).op);
                        row.predicate = node_pred(*x);
                    }
                    PlanOp::IndexNestedLoopJoin { ir: x, .. } => {
                        row.operator = "IndexNestedLoopJoin".into();
                        row.predicate = node_pred(*x);
                    }
                    PlanOp::MergeJoin { ir: x, .. } => {
                        row.operator = "MergeJoin".into();
                        row.predicate = node_pred(*x);
                    }
                    PlanOp::ChainJoin { conjs, lookup, .. } => {
                        row.operator = if *lookup {
                            "IndexNestedLoopJoin"
                        } else {
                            "Join"
                        }
                        .into();
                        row.predicate = joined(&w, conjs);
                    }
                    PlanOp::SortedAggregate { .. } => {
                        row.operator = "SortedAggregate".into();
                    }
                    PlanOp::Scan { access, .. } | PlanOp::ElementScan { access, .. } => {
                        row.operator = match n.op {
                            PlanOp::Scan { .. } => "Scan",
                            _ => "ElementScan",
                        }
                        .into();
                        row.object = Some(access.table.join("."));
                        row.access = Some(access.method.name().into());
                        row.index = access.index.clone();
                        if access.index.is_some() {
                            row.seek_columns = Some(access.seek_names.join(", "));
                        }
                        row.predicate = joined(&w, &access.predicate);
                        row.scan_check = Some(access.check.name().into());
                        row.exemption = access.exemption.as_ref().map(|(p, r)| format!("{p}: {r}"));
                        row.seeks = access
                            .doc
                            .as_ref()
                            .filter(|d| !d.paths.is_empty())
                            .map(|d| {
                                d.paths
                                    .iter()
                                    .map(|p| quoted(p))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            });
                    }
                }
                row
            })
            .collect()
    }
}

fn escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
}

fn field(out: &mut String, v: Option<&str>) {
    match v {
        None => out.push_str("\\N"),
        Some(s) => escape(out, s),
    }
}

/// The rows in text form, in the version epoch 1 writes: a header line, then one line per row, each ending with LF.
pub fn write_rows(rows: &[PlanRow]) -> String {
    write_rows_version(rows, VERSION)
}

/// The rows in the text form of format version `version` (1 to 4): versions 1 and 2 leave out `seeks`.
pub fn write_rows_version(rows: &[PlanRow], version: u32) -> String {
    let n = column_count(version);
    let mut out = COLUMNS[..n].join("\t");
    out.push('\n');
    for r in rows {
        let ints = [Some(r.node.to_string()), r.parent.map(|p| p.to_string())];
        let texts = [
            Some(&r.operator),
            r.object.as_ref(),
            r.access.as_ref(),
            r.index.as_ref(),
            r.seek_columns.as_ref(),
            r.predicate.as_ref(),
            r.scan_check.as_ref(),
            r.exemption.as_ref(),
        ];
        let tail = [
            r.estimate_rows.map(|n| n.to_string()),
            r.actual_rows.map(|n| n.to_string()),
            r.seeks.clone(),
        ];
        let mut fields: Vec<Option<String>> = ints.to_vec();
        fields.extend(texts.iter().map(|t| t.cloned()));
        fields.extend(tail);
        fields.truncate(n);
        for (i, f) in fields.iter().enumerate() {
            if i > 0 {
                out.push('\t');
            }
            field(&mut out, f.as_deref());
        }
        out.push('\n');
    }
    out
}

/// Checks that rows hold only the values of format version `version` (1 to 4): a version 1, 2 or 3 file has no
/// `NodeScan`, `Expand` or `PathSearch`, a version 1 or 2 file no `seeks`, and a version 1 file no `MergeJoin`,
/// `SortedAggregate` or `index-scan`. Returns the first row that breaks it and why.
pub fn check_version(rows: &[PlanRow], version: u32) -> Result<(), String> {
    if !(1..=4).contains(&version) {
        return Err(format!("crossdb-plan has no version {version}"));
    }
    for r in rows {
        if version < 4 && V4_OPERATORS.contains(&r.operator.as_str()) {
            return Err(format!(
                "node {}: `{}` is a version 4 operator",
                r.node, r.operator
            ));
        }
        if version < 3 && r.seeks.is_some() {
            return Err(format!("node {}: `seeks` is a version 3 column", r.node));
        }
        if version < 2 && V2_OPERATORS.contains(&r.operator.as_str()) {
            return Err(format!(
                "node {}: `{}` is a version 2 operator",
                r.node, r.operator
            ));
        }
        if version < 2 && r.access.as_deref() == Some(V2_ACCESS) {
            return Err(format!(
                "node {}: `{V2_ACCESS}` is a version 2 access",
                r.node
            ));
        }
    }
    Ok(())
}

/// Why rows text didn't read: its line and column (from 1) and what is wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowsError {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

impl fmt::Display for RowsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for RowsError {}

fn unescape(s: &str, line: usize, col0: usize) -> Result<Option<String>, RowsError> {
    if s == "\\N" {
        return Ok(None);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().enumerate();
    while let Some((i, c)) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let err = |m: &str| RowsError {
            line,
            col: col0 + i,
            message: m.into(),
        };
        match chars.next() {
            Some((_, '\\')) => out.push('\\'),
            Some((_, 't')) => out.push('\t'),
            Some((_, 'n')) => out.push('\n'),
            Some((_, 'r')) => out.push('\r'),
            Some((_, 'N')) => return Err(err("\\N is only valid as a whole field")),
            Some((_, x)) => return Err(err(&format!("unknown escape \\{x}"))),
            None => return Err(err("a field ends with a lone backslash")),
        }
    }
    Ok(Some(out))
}

fn int<T: std::str::FromStr>(
    v: Option<String>,
    line: usize,
    col: usize,
) -> Result<Option<T>, RowsError> {
    let Some(s) = v else { return Ok(None) };
    let canonical = {
        let d = s.strip_prefix('-').unwrap_or(&s);
        !d.is_empty()
            && d.bytes().all(|b| b.is_ascii_digit())
            && (d == "0" || !d.starts_with('0'))
            && s != "-0"
    };
    if !canonical {
        return Err(RowsError {
            line,
            col,
            message: format!("`{s}` isn't a number in canonical decimal form"),
        });
    }
    s.parse::<T>().map(Some).map_err(|_| RowsError {
        line,
        col,
        message: format!("`{s}` doesn't fit the column's type"),
    })
}

/// Reads rows text of the version epoch 1 writes: the header, then the rows. Every rule of the wiki page's "Text
/// form" is checked.
pub fn read_rows(text: &str) -> Result<Vec<PlanRow>, RowsError> {
    read_rows_version(text, VERSION)
}

/// Reads rows text of format version `version` (1 to 4); a version 1 or 2 row's `seeks` is `None`.
pub fn read_rows_version(text: &str, version: u32) -> Result<Vec<PlanRow>, RowsError> {
    let columns = &COLUMNS[..column_count(version)];
    let at = |line: usize, col: usize, m: String| RowsError {
        line,
        col,
        message: m,
    };
    if text.contains('\r') {
        let line = text[..text.find('\r').unwrap_or(0)].matches('\n').count() + 1;
        return Err(at(line, 1, "a line ends with CR".into()));
    }
    if !text.ends_with('\n') {
        return Err(at(
            text.lines().count().max(1),
            1,
            "the last line has no LF".into(),
        ));
    }
    let mut lines = text[..text.len() - 1].split('\n').enumerate();
    match lines.next() {
        Some((_, h)) if h == columns.join("\t") => {}
        _ => {
            return Err(at(
                1,
                1,
                format!(
                    "the header isn't version {version}'s {} column names separated by tabs",
                    columns.len()
                ),
            ));
        }
    }
    let mut out = Vec::new();
    for (i, l) in lines {
        let line = i + 1;
        let parts: Vec<&str> = l.split('\t').collect();
        if parts.len() != columns.len() {
            return Err(at(
                line,
                1,
                format!("{} fields, not {}", parts.len(), columns.len()),
            ));
        }
        let mut col = 1;
        let mut vals = Vec::with_capacity(parts.len());
        let mut cols = Vec::with_capacity(parts.len());
        for p in &parts {
            vals.push(unescape(p, line, col)?);
            cols.push(col);
            col += p.chars().count() + 1;
        }
        let mut v = vals.into_iter();
        let mut next = || v.next().flatten();
        let node = int::<i32>(next(), line, cols[0])?
            .ok_or_else(|| at(line, cols[0], "node is never null".into()))?;
        let parent = int::<i32>(next(), line, cols[1])?;
        let operator = next().ok_or_else(|| at(line, cols[2], "operator is never null".into()))?;
        let row = PlanRow {
            node,
            parent,
            operator,
            object: next(),
            access: next(),
            index: next(),
            seek_columns: next(),
            predicate: next(),
            scan_check: next(),
            exemption: next(),
            estimate_rows: int::<i64>(next(), line, cols[10])?,
            actual_rows: int::<i64>(next(), line, cols[11])?,
            seeks: next(),
        };
        if let Some(a) = &row.access
            && !ACCESS.contains(&a.as_str())
        {
            return Err(at(line, cols[4], format!("`{a}` isn't an access")));
        }
        if let Some(s) = &row.scan_check
            && !SCAN_CHECK.contains(&s.as_str())
        {
            return Err(at(line, cols[8], format!("`{s}` isn't a scan check")));
        }
        out.push(row);
    }
    Ok(out)
}
