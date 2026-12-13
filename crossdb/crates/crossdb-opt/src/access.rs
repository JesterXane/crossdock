//! Choosing one table read's access path (DB 46 decision 13; wiki CrossDB-CrossQL-Reference, "Access paths").
//!
//! A read's **candidates** are the table's indexes, its primary key and its `UNIQUE` constraints. Its **usable
//! conjuncts** are equalities and ranges between one of its columns and a value known before the read. For each
//! candidate the planner takes the longest prefix of its columns with an equality, then a range on the next
//! column; the candidate with the most matched columns wins, then the most equalities, then a unique one, then the
//! first in candidate order.

use std::sync::Arc;

use crossdb_catalog::{Index, Table};
use crossdb_ir::expr::Arg;
use crossdb_ir::{ColSet, Expr, ExprId, Func, Ir};

use crate::plan::{Access, Method, ScanCheck};

/// One candidate: an index or a key read as a unique ascending index.
pub(crate) struct Candidate {
    pub(crate) label: String,
    pub(crate) columns: Vec<usize>,
    pub(crate) unique: bool,
}

pub(crate) fn candidates(table: &Table, indexes: &[Arc<Index>]) -> Vec<Candidate> {
    let mut out = Vec::new();
    for ix in indexes {
        out.push(Candidate {
            label: name_text(&ix.name),
            columns: ix.columns.iter().map(|(c, _)| *c).collect(),
            unique: ix.unique,
        });
    }
    if let Some(pk) = &table.primary_key {
        out.push(Candidate {
            label: pk
                .name
                .as_ref()
                .map_or_else(|| "PRIMARY KEY".to_owned(), |n| n.text.clone()),
            columns: pk.columns.clone(),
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
            columns: k.columns.clone(),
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

/// The usable conjuncts of one read.
#[derive(Default, Debug)]
pub(crate) struct Usable {
    eq: Vec<Use>,
    range: Vec<Use>,
    /// Equalities with no conjunct: a graph element looked up through its endpoint or key columns.
    implicit: Vec<usize>,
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
}

/// The access chosen for one read, and whether it is a lookup on another input's columns.
pub(crate) struct Chosen {
    pub access: Access,
    pub lookup: bool,
}

/// Chooses the access path of one read of `table`.
pub(crate) fn choose(table: &Table, indexes: &[Arc<Index>], u: &Usable) -> Chosen {
    let cands = candidates(table, indexes);
    // (matched, equalities, unique, -order) of the best so far.
    let mut best: Option<(usize, usize, bool, usize, usize)> = None;
    for (i, cand) in cands.iter().enumerate() {
        let eqs = cand.columns.iter().take_while(|c| u.has_eq(**c)).count();
        let range = cand
            .columns
            .get(eqs)
            .is_some_and(|c| u.range.iter().any(|r| r.column == *c));
        let matched = eqs + usize::from(range);
        if matched == 0 {
            continue;
        }
        let better = match best {
            None => true,
            Some((m, e, un, _, _)) => (matched, eqs, cand.unique) > (m, e, un),
        };
        if better {
            best = Some((matched, eqs, cand.unique, i, usize::from(range)));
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
    };
    let mut lookup = false;
    if let Some((matched, eqs, _, i, range)) = best {
        let cand = &cands[i];
        access.method = if range == 1 {
            Method::IndexRange
        } else {
            Method::IndexSeek
        };
        access.index = Some(cand.label.clone());
        access.seek_columns = cand.columns[..matched].to_vec();
        access.seek_names = access.seek_columns.iter().map(|c| name(*c)).collect();
        access.index_columns = cand.columns.clone();
        for (k, col) in cand.columns[..matched].iter().enumerate() {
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
