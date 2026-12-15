//! Choosing one table read's access path (DB 46 decision 13; wiki CrossDB-CrossQL-Reference, "Access paths").
//!
//! A read's **candidates** are the table's indexes, its primary key and its `UNIQUE` constraints. Its **usable
//! conjuncts** are equalities and ranges between one of its columns and a value known before the read. For each
//! candidate the planner takes the longest prefix of its columns with an equality, then a range on the next
//! column; the candidate with the most matched columns wins, then the most equalities, then a unique one, then the
//! first in candidate order.
//!
//! A path or inverted index (DB 18 decisions 278 to 282 and 287) is a candidate too. Its path key part matches a
//! `JSON_EXISTS(doc, 'P ? (@ op literal)')` or `JSON_VALUE(doc, 'P' RETURNING T) op v` conjunct ([`DocUse`]), and an
//! inverted index's two key parts match a `JSON_EXISTS` one, sought once per stored path its chain can match. A
//! document key part ends the matched prefix, and such a candidate is never read as an index scan.

use std::sync::Arc;

use crossdb_catalog::{Index, IndexKind, Table};
use crossdb_ir::expr::Arg;
use crossdb_ir::{ColSet, Expr, ExprId, Func, Ir};
use crossdb_jsonpath::index::{self as pathindex, Op, Step};
use crossdb_types::document::Document;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::plan::{Access, DocSeek, DocValue, Method, ScanCheck};

/// One key part of a candidate.
#[derive(Clone, Debug)]
pub(crate) enum Part {
    Col(usize),
    /// A path key part: the column, the path's text as written, its chain and mode when it is one, and its type.
    Path {
        column: usize,
        text: String,
        chain: Option<(bool, Vec<Step>)>,
        ty: Type,
    },
    /// An inverted index's two key parts: the leaf's path, then its value.
    InvPath(usize),
    InvValue(usize),
}

/// One candidate: an index or a key read as a unique ascending index.
pub(crate) struct Candidate {
    pub(crate) label: String,
    pub(crate) parts: Vec<Part>,
    pub(crate) unique: bool,
}

impl Candidate {
    /// The key columns of a candidate whose key parts are all columns; `None` for a path or inverted index.
    pub(crate) fn columns(&self) -> Option<Vec<usize>> {
        self.parts
            .iter()
            .map(|p| match p {
                Part::Col(c) => Some(*c),
                _ => None,
            })
            .collect()
    }
}

/// The candidates whose key parts are all columns, with those columns: the ones an index scan can read in order.
pub(crate) fn plain_candidates(
    table: &Table,
    indexes: &[Arc<Index>],
) -> Vec<(Candidate, Vec<usize>)> {
    candidates(table, indexes)
        .into_iter()
        .filter_map(|c| c.columns().map(|cols| (c, cols)))
        .collect()
}

fn index_parts(ix: &Index) -> Vec<Part> {
    let mut parts: Vec<Part> = ix.columns.iter().map(|(c, _)| Part::Col(*c)).collect();
    match &ix.kind {
        IndexKind::Columns => {}
        IndexKind::Path(p) => {
            let chain = crossdb_jsonpath::parse::parse(&p.path)
                .ok()
                .and_then(|path| Some((path.strict, pathindex::chain(&path.expr)?)));
            let part = Part::Path {
                column: p.column,
                text: p.path.clone(),
                chain,
                ty: p.ty.clone(),
            };
            parts.insert(p.at.min(parts.len()), part);
        }
        IndexKind::Inverted { column } => {
            parts = vec![Part::InvPath(*column), Part::InvValue(*column)];
        }
    }
    parts
}

pub(crate) fn candidates(table: &Table, indexes: &[Arc<Index>]) -> Vec<Candidate> {
    let mut out = Vec::new();
    for ix in indexes {
        out.push(Candidate {
            label: name_text(&ix.name),
            parts: index_parts(ix),
            unique: ix.unique,
        });
    }
    if let Some(pk) = &table.primary_key {
        out.push(Candidate {
            label: pk
                .name
                .as_ref()
                .map_or_else(|| "PRIMARY KEY".to_owned(), |n| n.text.clone()),
            parts: pk.columns.iter().map(|c| Part::Col(*c)).collect(),
            unique: true,
        });
    }
    for k in &table.unique {
        let label = match &k.name {
            Some(n) => n.text.clone(),
            None => {
                let cols: Vec<&str> = k
                    .columns
                    .iter()
                    .map(|c| table.columns[*c].name.text.as_str())
                    .collect();
                format!("UNIQUE ({})", cols.join(", "))
            }
        };
        out.push(Candidate {
            label,
            parts: k.columns.iter().map(|c| Part::Col(*c)).collect(),
            unique: true,
        });
    }
    out
}

/// A catalog name's parts joined by `.`, as stored (wiki CrossDB-Plan-Format, "Names").
pub(crate) fn name_text(n: &crossdb_catalog::Name) -> String {
    n.parts
        .iter()
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join(".")
}

/// Splits a predicate at `and` into its conjuncts, appending them to `out`.
pub(crate) fn conjuncts(ir: &Ir, e: ExprId, out: &mut Vec<ExprId>) {
    if let Expr::Call {
        func: Func::And,
        args,
        ..
    } = ir.expr(e)
    {
        for a in args {
            if let Arg::Expr(x) = a {
                conjuncts(ir, *x, out);
            }
        }
    } else {
        out.push(e);
    }
}

/// Whether `e` is a value known before the read: a constant, a parameter, a column of `known`, or a cast of one.
/// Returns whether it names a column of `lookup` (the other input of a join, making the read a lookup).
fn known(ir: &Ir, e: ExprId, known_cols: &ColSet, lookup: &ColSet) -> Option<bool> {
    match ir.expr(e) {
        Expr::Lit { .. } | Expr::Param(_) => Some(false),
        Expr::Col(c) if known_cols.contains(*c) => Some(lookup.contains(*c)),
        Expr::Cast { arg, .. } => known(ir, *arg, known_cols, lookup),
        _ => None,
    }
}

/// A usable conjunct: the table column it restricts, the conjunct, and whether it is a lookup.
#[derive(Clone, Copy, Debug)]
struct Use {
    column: usize,
    conj: ExprId,
    lookup: bool,
}

/// What a document conjunct tests (DB 18 decision 280).
#[derive(Clone, Debug)]
enum DocForm {
    /// `JSON_EXISTS(doc, 'P ? (@ op literal)')`.
    Exists(pathindex::FilterPath),
    /// `JSON_VALUE(doc, 'P' RETURNING ty) op value`, with P a chain of member steps.
    Value {
        strict: bool,
        steps: Vec<Step>,
        ty: Type,
        op: Op,
        value: ExprId,
    },
}

/// A usable document conjunct: the document column it reads, what it tests, the conjunct, and whether it is a
/// lookup.
#[derive(Clone, Debug)]
struct DocUse {
    column: usize,
    form: DocForm,
    conj: ExprId,
    lookup: bool,
}

/// The usable conjuncts of one read.
#[derive(Default, Debug)]
pub(crate) struct Usable {
    eq: Vec<Use>,
    range: Vec<Use>,
    /// Equalities with no conjunct: a graph element looked up through its endpoint or key columns.
    implicit: Vec<usize>,
    doc: Vec<DocUse>,
}

/// The option group `name` of a call's arguments, if it has one.
fn group<'a>(args: &'a [Arg], name: &str) -> Option<&'a [Arg]> {
    args.iter().find_map(|a| match a {
        Arg::Group(g, xs) if g == name => Some(xs.as_slice()),
        _ => None,
    })
}

/// Whether the option group `name` is absent or one of the words `ok`: a behavior that keeps the rows an index
/// seek leaves out from mattering (no default value, no error raised).
fn behavior_is(args: &[Arg], name: &str, ok: &[&str]) -> bool {
    match group(args, name) {
        None => true,
        Some([Arg::Word(w)]) => ok.contains(&w.as_str()),
        Some(_) => false,
    }
}

/// The path text of a SQL/JSON query function's second argument when it is a text constant, parsed.
fn path_arg(ir: &Ir, args: &[Arg]) -> Option<crossdb_jsonpath::parse::Path> {
    let e = args.iter().filter_map(Arg::expr).nth(1)?;
    let Expr::Lit {
        value: Some(Value::Text(t)),
        ..
    } = ir.expr(e)
    else {
        return None;
    };
    crossdb_jsonpath::parse::parse(t).ok()
}

/// The comparison of a `Func` with its operands swapped, as an index [`Op`].
fn op_of(f: &Func, swapped: bool) -> Option<Op> {
    let op = match f {
        Func::Eq => Op::Eq,
        Func::Lt => Op::Lt,
        Func::Le => Op::Le,
        Func::Gt => Op::Gt,
        Func::Ge => Op::Ge,
        _ => return None,
    };
    Some(if swapped {
        match op {
            Op::Lt => Op::Gt,
            Op::Le => Op::Ge,
            Op::Gt => Op::Lt,
            Op::Ge => Op::Le,
            o => o,
        }
    } else {
        op
    })
}

/// Whether a JSON literal is of the kind a path key part of type `ty` compares it as: a string for `TEXT`, a number
/// for a numeric type, a boolean for `BOOLEAN` (decision 280).
fn literal_fits(lit: &Document, ty: &Type) -> bool {
    match lit {
        Document::String(_) => *ty == Type::Text,
        Document::Bool(_) => *ty == Type::Boolean,
        Document::Number(_) => matches!(
            ty,
            Type::Int8
                | Type::Int16
                | Type::Int32
                | Type::Int64
                | Type::Int128
                | Type::Int256
                | Type::UInt8
                | Type::UInt16
                | Type::UInt32
                | Type::UInt64
                | Type::UInt128
                | Type::UInt256
                | Type::Decimal { .. }
                | Type::Float16
                | Type::Float32
                | Type::Float64
                | Type::Float128
                | Type::Float256
        ),
        _ => false,
    }
}

impl Usable {
    /// Classifies `conjs` for a read whose columns `col_of` recognizes.
    pub(crate) fn new(
        ir: &Ir,
        conjs: &[ExprId],
        col_of: &dyn Fn(ExprId) -> Option<usize>,
        known_cols: &ColSet,
        lookup: &ColSet,
    ) -> Usable {
        let mut u = Usable::default();
        for &c in conjs {
            let Expr::Call { func, args, .. } = ir.expr(c) else {
                continue;
            };
            let vals: Vec<ExprId> = args.iter().filter_map(Arg::expr).collect();
            match (func, vals.as_slice()) {
                (Func::Eq | Func::Lt | Func::Le | Func::Gt | Func::Ge, [a, b]) => {
                    let side = |x: ExprId, y: ExprId| {
                        let column = col_of(x)?;
                        let lookup = known(ir, y, known_cols, lookup)?;
                        Some(Use {
                            column,
                            conj: c,
                            lookup,
                        })
                    };
                    if let Some(us) = side(*a, *b).or_else(|| side(*b, *a)) {
                        if *func == Func::Eq {
                            u.eq.push(us);
                        } else {
                            u.range.push(us);
                        }
                    }
                }
                (Func::Between, [x, lo, hi]) => {
                    if let (Some(column), Some(l1), Some(l2)) = (
                        col_of(*x),
                        known(ir, *lo, known_cols, lookup),
                        known(ir, *hi, known_cols, lookup),
                    ) {
                        u.range.push(Use {
                            column,
                            conj: c,
                            lookup: l1 || l2,
                        });
                    }
                }
                _ => {}
            }
            if let Some(d) = doc_use(ir, c, col_of, known_cols, lookup) {
                u.doc.push(d);
            }
        }
        u
    }

    /// Adds equalities on `columns` that no conjunct states (a graph lookup).
    pub(crate) fn add_implicit(&mut self, columns: &[usize]) {
        self.implicit.extend_from_slice(columns);
    }

    fn has_eq(&self, column: usize) -> bool {
        self.implicit.contains(&column) || self.eq.iter().any(|u| u.column == column)
    }

    /// The first document conjunct a path key part answers: on its column, with the same chain and mode, and a
    /// literal or type that fits its type.
    fn path_use(&self, column: usize, strict: bool, steps: &[Step], ty: &Type) -> Option<&DocUse> {
        self.doc.iter().find(|d| {
            d.column == column
                && match &d.form {
                    DocForm::Exists(f) => {
                        f.strict == strict && f.steps == steps && literal_fits(&f.literal, ty)
                    }
                    DocForm::Value {
                        strict: s,
                        steps: st,
                        ty: t,
                        ..
                    } => *s == strict && st == steps && t == ty,
                }
        })
    }

    /// The first `JSON_EXISTS` conjunct an inverted index on `column` answers, with its stored paths.
    fn inverted_use(&self, column: usize) -> Option<(&DocUse, Vec<String>)> {
        self.doc.iter().find_map(|d| match &d.form {
            DocForm::Exists(f)
                if d.column == column
                    && (f.op == Op::Eq || !matches!(f.literal, Document::Bool(_))) =>
            {
                Some((d, pathindex::leaf_paths(f.strict, &f.steps)?))
            }
            _ => None,
        })
    }
}

/// `c` as a document conjunct, when it is one an index can answer.
fn doc_use(
    ir: &Ir,
    c: ExprId,
    col_of: &dyn Fn(ExprId) -> Option<usize>,
    known_cols: &ColSet,
    lookup: &ColSet,
) -> Option<DocUse> {
    let Expr::Call { func, args, .. } = ir.expr(c) else {
        return None;
    };
    if *func == Func::JsonExists {
        // Rows the seek leaves out are false here; `ERROR ON ERROR` would have raised an error for some of them.
        if group(args, "passing").is_some() || !behavior_is(args, "on_error", &["false", "unknown"])
        {
            return None;
        }
        let column = col_of(args.iter().filter_map(Arg::expr).next()?)?;
        let f = pathindex::filter_path(&path_arg(ir, args)?)?;
        return Some(DocUse {
            column,
            form: DocForm::Exists(f),
            conj: c,
            lookup: false,
        });
    }
    // `JSON_VALUE(doc, 'P' RETURNING T) op v`, in either order.
    let vals: Vec<ExprId> = args.iter().filter_map(Arg::expr).collect();
    let [a, b] = vals.as_slice() else {
        return None;
    };
    let side = |jv: ExprId, v: ExprId, swapped: bool| -> Option<DocUse> {
        let Expr::Call {
            func: Func::JsonValue,
            ty,
            args: jargs,
        } = ir.expr(jv)
        else {
            return None;
        };
        if group(jargs, "passing").is_some()
            || !behavior_is(jargs, "on_empty", &["null"])
            || !behavior_is(jargs, "on_error", &["null"])
        {
            return None;
        }
        let column = col_of(jargs.iter().filter_map(Arg::expr).next()?)?;
        let path = path_arg(ir, jargs)?;
        let steps = pathindex::chain(&path.expr)?;
        if steps.contains(&Step::Array) {
            return None;
        }
        // A text comparison under a column's collation could equal values the index's binary order keeps apart.
        let known_value = known(ir, v, known_cols, lookup)?;
        if *ty == Type::Text && !matches!(ir.expr(v), Expr::Lit { .. } | Expr::Param(_)) {
            return None;
        }
        Some(DocUse {
            column,
            form: DocForm::Value {
                strict: path.strict,
                steps,
                ty: ty.clone(),
                op: op_of(func, swapped)?,
                value: v,
            },
            conj: c,
            lookup: known_value,
        })
    };
    side(*a, *b, false).or_else(|| side(*b, *a, true))
}

/// The access chosen for one read, and whether it is a lookup on another input's columns.
pub(crate) struct Chosen {
    pub access: Access,
    pub lookup: bool,
}

/// A candidate's rank: matched key parts, not an inverted index, equalities, unique (decision 288).
type Rank = (usize, bool, usize, bool);

/// Chooses the access path of one read of `table`.
pub(crate) fn choose(table: &Table, indexes: &[Arc<Index>], u: &Usable) -> Chosen {
    let cands = candidates(table, indexes);
    // The best so far: its rank (matched key parts, not an inverted index, equalities, unique), its candidate
    // order and its match. Decision 288: a document key part counts as one, and a path index ranks before an
    // inverted index.
    let mut best: Option<(Rank, usize, Match)> = None;
    for (i, cand) in cands.iter().enumerate() {
        let m = matched(cand, u);
        if m.rank == 0 {
            continue;
        }
        let inverted = matches!(cand.parts.first(), Some(Part::InvPath(_)));
        let rank = (m.rank, !inverted, m.eqs, cand.unique);
        if best.as_ref().is_none_or(|(r, _, _)| rank > *r) {
            best = Some((rank, i, m));
        }
    }
    let name = |c: usize| table.columns[c].name.text.clone();
    let mut equality: Vec<usize> =
        u.eq.iter()
            .map(|x| x.column)
            .chain(u.implicit.iter().copied())
            .collect();
    equality.sort_unstable();
    equality.dedup();
    let mut access = Access {
        table: table.name.parts.iter().map(|p| p.text.clone()).collect(),
        method: Method::FullScan,
        index: None,
        seek_columns: Vec::new(),
        seek_names: Vec::new(),
        index_columns: Vec::new(),
        predicate: Vec::new(),
        filter: Vec::new(),
        check: ScanCheck::Refused,
        exemption: None,
        equality_names: equality.iter().map(|c| name(*c)).collect(),
        doc: None,
    };
    let mut lookup = false;
    if let Some((_, i, m)) = best {
        let (matched, eqs, range) = (m.used, m.eqs, m.range);
        let cand = &cands[i];
        access.method = if range == 1 {
            Method::IndexRange
        } else {
            Method::IndexSeek
        };
        access.index = Some(cand.label.clone());
        access.check = ScanCheck::Indexed;
        let Some(columns) = cand.columns() else {
            lookup = doc_access(&mut access, cand, u, matched, &name);
            return Chosen { access, lookup };
        };
        access.seek_columns = columns[..matched].to_vec();
        access.seek_names = access.seek_columns.iter().map(|c| name(*c)).collect();
        access.index_columns = columns.clone();
        for (k, col) in columns[..matched].iter().enumerate() {
            if k < eqs {
                if let Some(x) = u.eq.iter().find(|x| x.column == *col) {
                    access.predicate.push(x.conj);
                    lookup |= x.lookup;
                } else {
                    // An implicit graph lookup.
                    lookup = true;
                }
            } else {
                for r in u.range.iter().filter(|r| r.column == *col) {
                    access.predicate.push(r.conj);
                    lookup |= r.lookup;
                }
            }
        }
        access.check = ScanCheck::Indexed;
    } else if table.temporary {
        access.check = ScanCheck::NotChecked;
    } else if let Some(p) = table.rule5.paths.iter().find(|p| {
        p.allow_scan.is_some() && !p.columns.is_empty() && p.columns.iter().all(|c| u.has_eq(*c))
    }) {
        access.check = ScanCheck::Exempt;
        access.exemption = Some((
            p.name.text.clone(),
            p.allow_scan.clone().unwrap_or_default(),
        ));
    }
    Chosen { access, lookup }
}

/// How much of a candidate's key the usable conjuncts match.
struct Match {
    /// The matched key parts for ranking; a document key part counts as one (decision 288).
    rank: usize,
    /// The key parts the read uses: an inverted index's path and value both.
    used: usize,
    eqs: usize,
    /// 1 when the last part used has a range.
    range: usize,
}

/// A leading run of column equalities, then a range on a column, or a document key part (decision 280), which
/// ends the prefix.
fn matched(cand: &Candidate, u: &Usable) -> Match {
    let m = |rank: usize, used: usize, eqs: usize, range: usize| Match {
        rank,
        used,
        eqs,
        range,
    };
    let mut eqs = 0;
    for part in &cand.parts {
        match part {
            Part::Col(c) if u.has_eq(*c) => eqs += 1,
            Part::Col(c) => {
                let r = usize::from(u.range.iter().any(|x| x.column == *c));
                return m(eqs + r, eqs + r, eqs, r);
            }
            Part::Path {
                column,
                chain: Some((strict, steps)),
                ty,
                ..
            } => {
                return match u.path_use(*column, *strict, steps, ty) {
                    Some(d) if doc_op(d) == Op::Eq => m(eqs + 1, eqs + 1, eqs + 1, 0),
                    Some(_) => m(eqs + 1, eqs + 1, eqs, 1),
                    None => m(eqs, eqs, eqs, 0),
                };
            }
            Part::Path { .. } | Part::InvValue(_) => return m(eqs, eqs, eqs, 0),
            Part::InvPath(c) => {
                return match u.inverted_use(*c) {
                    Some((d, _)) if doc_op(d) == Op::Eq => m(eqs + 1, eqs + 2, eqs + 1, 0),
                    Some(_) => m(eqs + 1, eqs + 2, eqs, 1),
                    None => m(eqs, eqs, eqs, 0),
                };
            }
        }
    }
    m(eqs, eqs, eqs, 0)
}

fn doc_op(d: &DocUse) -> Op {
    match &d.form {
        DocForm::Exists(f) => f.op,
        DocForm::Value { op, .. } => *op,
    }
}

/// A key part as the plan's `seek_columns` names it (wiki CrossDB-Plan-Format, "Names").
fn part_name(p: &Part, name: &dyn Fn(usize) -> String) -> String {
    match p {
        Part::Col(c) => name(*c),
        Part::Path { column, text, .. } => {
            format!("{} PATH '{}'", name(*column), text.replace('\'', "''"))
        }
        Part::InvPath(c) => format!("{} PATH", name(*c)),
        Part::InvValue(c) => format!("{} VALUE", name(*c)),
    }
}

/// Fills `access` for the `matched` key parts of a path or inverted index candidate; returns whether it is a
/// lookup. The column parts before the document part are sought by equality, as for any index.
fn doc_access(
    access: &mut Access,
    cand: &Candidate,
    u: &Usable,
    matched: usize,
    name: &dyn Fn(usize) -> String,
) -> bool {
    let mut lookup = false;
    access.seek_names = cand.parts[..matched]
        .iter()
        .map(|p| part_name(p, name))
        .collect();
    for (k, part) in cand.parts[..matched].iter().enumerate() {
        match part {
            Part::Col(c) => {
                access.seek_columns.push(*c);
                if let Some(x) = u.eq.iter().find(|x| x.column == *c) {
                    access.predicate.push(x.conj);
                    lookup |= x.lookup;
                } else {
                    lookup = true;
                }
            }
            Part::Path {
                column,
                chain: Some((strict, steps)),
                ty,
                ..
            } => {
                let Some(d) = u.path_use(*column, *strict, steps, ty) else {
                    continue;
                };
                access.predicate.push(d.conj);
                lookup |= d.lookup;
                access.doc = Some(DocSeek {
                    at: k,
                    column: *column,
                    paths: Vec::new(),
                    op: doc_op(d),
                    value: doc_value(d),
                    ty: ty.clone(),
                });
            }
            Part::InvPath(c) => {
                let Some((d, paths)) = u.inverted_use(*c) else {
                    continue;
                };
                access.predicate.push(d.conj);
                access.doc = Some(DocSeek {
                    at: k,
                    column: *c,
                    paths,
                    op: doc_op(d),
                    value: doc_value(d),
                    ty: Type::Any,
                });
                break;
            }
            Part::Path { .. } | Part::InvValue(_) => {}
        }
    }
    lookup
}

fn doc_value(d: &DocUse) -> DocValue {
    match &d.form {
        DocForm::Exists(f) => DocValue::Literal(f.literal.clone()),
        DocForm::Value { value, .. } => DocValue::Expr(*value),
    }
}
